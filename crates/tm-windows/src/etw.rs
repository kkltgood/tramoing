//! ETW 实时会话：订阅读 `Microsoft-Windows-Kernel-Network` 的 TCP/UDP 事件。
//!
//! # 为什么非得走 ETW
//!
//! Windows 没有普通权限的「按进程字节数」API。`GetExtendedTcpTable` 只给连接表，
//! 不给字节；`GetPerTcpConnectionEStats` 既要管理员又只能逐连接轮询。
//! 唯一能拿到 PID 级字节流的就是 ETW 的内核网络 provider，代价是必须提权。
//!
//! # 事件布局
//!
//! 内核网络事件的前 8 字节是 `PID:u32, size:u32`，之后是 v4/v6 的地址与端口。
//! 地址解析和回环过滤见 [`crate::network`]，避免把代理在本机的转发算成网络流量。
//!
//! 只订阅计费用的 Send/Receive 事件；连接、断开、重传等事件不计字节。
//! 事件 ID 对照 Microsoft-Windows-Kernel-Network manifest。

use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_BAD_LENGTH, ERROR_BUSY, ERROR_CTX_CLOSE_PENDING,
    ERROR_NOT_READY, ERROR_RETRY, ERROR_SUCCESS, ERROR_WMI_INSTANCE_NOT_FOUND, ERROR_WMI_TRY_AGAIN,
};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, CONTROLTRACE_HANDLE,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD, EVENT_TRACE_CONTROL_STOP,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, PROCESSTRACE_HANDLE,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, WNODE_FLAG_TRACED_GUID,
};

use crate::agg::Aggregator;
use crate::network::{decode_event_checked, DecodeError};
use crate::proto::NetworkHealth;

/// `Microsoft-Windows-Kernel-Network`
const PROVIDER: windows_sys::core::GUID =
    windows_sys::core::GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);

/// `EVENT_TRACE_REAL_TIME_MODE`
const REAL_TIME_MODE: u32 = 0x0000_0100;

/// 诊断开关：把每个事件的原始内容写进日志文件，用于校准事件表。
static DUMP_EVENTS: AtomicBool = AtomicBool::new(false);
static UNSUPPORTED_VERSIONS: AtomicU64 = AtomicU64::new(0);
static MALFORMED_EVENTS: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_EVENTS: AtomicU64 = AtomicU64::new(0);
static LAST_REJECTED_DESCRIPTOR: AtomicU64 = AtomicU64::new(0);
static POISON_REPORTED: AtomicBool = AtomicBool::new(false);

/// Read outside the ETW callback; diagnostics and formatting belong to the
/// one-second publishing thread, never to the high-volume event path.
pub fn health() -> NetworkHealth {
    NetworkHealth {
        unsupported_versions: UNSUPPORTED_VERSIONS.load(Ordering::Relaxed),
        malformed_events: MALFORMED_EVENTS.load(Ordering::Relaxed),
        unknown_events: UNKNOWN_EVENTS.load(Ordering::Relaxed),
    }
}

pub fn log_health() {
    let health = health();
    let descriptor = LAST_REJECTED_DESCRIPTOR.load(Ordering::Relaxed);
    log::warn!(target: "tramoing::helper",
        "ETW 网络事件解析异常：不支持的版本 {}，截断数据 {}，最近 id={} version={}；未知事件 {}",
        health.unsupported_versions, health.malformed_events, descriptor >> 8, descriptor & 0xff,
        UNKNOWN_EVENTS.load(Ordering::Relaxed));
}

/// StartTrace/ControlTrace write session metadata back into this allocation.
/// Reserve both UTF-16 name slots, including their terminators, even for a
/// real-time session with no log file. A header followed by only the exact
/// session name leaves no room for additional metadata returned by Windows.
#[repr(C)]
struct TraceProperties {
    properties: EVENT_TRACE_PROPERTIES,
    logger_name: [u16; 1025],
    log_file_name: [u16; 1025],
}

impl TraceProperties {
    fn new() -> Self {
        // SAFETY: the header and UTF-16 arrays have valid all-zero values.
        let mut value: Self = unsafe { std::mem::zeroed() };
        value.properties.Wnode.BufferSize = size_of::<Self>() as u32;
        value.properties.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        value.properties.LogFileMode = REAL_TIME_MODE;
        value.properties.FlushTimer = 1;
        value.properties.LoggerNameOffset = std::mem::offset_of!(Self, logger_name) as u32;
        // Zero disables file output; the reserved slot is only output capacity.
        value.properties.LogFileNameOffset = 0;
        value
    }

    fn as_mut_ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        // Derive from the whole allocation: the API also writes the tail slots.
        (self as *mut Self).cast()
    }
}

fn start_trace(
    handle: &mut CONTROLTRACE_HANDLE,
    logger_name: &[u16],
    properties: &mut TraceProperties,
) -> u32 {
    // Both StartTraceW and ControlTraceW are in/out APIs. Never reuse their
    // output (e.g. offsets, flags or sizes) as the input of a subsequent start.
    *properties = TraceProperties::new();
    // SAFETY: the name is NUL-terminated and the aligned properties allocation
    // includes the writable name slots declared by Wnode.BufferSize.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Etw::StartTraceW(
            handle,
            logger_name.as_ptr(),
            properties.as_mut_ptr(),
        )
    }
}

/// 安装时移除改名前遗留的采集会话；旧助手仍存活时不抢占它的会话。
pub(crate) fn stop_legacy_session() -> Result<(), String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let _owner = loop {
        match crate::instance::InstanceGuard::acquire("Global\\TrafficMonitor-Etw-Owner") {
            Ok(Some(owner)) => break owner,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Ok(None) => return Err("旧采集助手仍在运行，请退出后重新安装".into()),
            Err(code) => return Err(format!("检查旧采集助手失败（Win32 错误 {code}）")),
        }
    };
    let name: Vec<u16> = "TrafficMonitor-Etw".encode_utf16().chain(Some(0)).collect();
    let mut properties = TraceProperties::new();
    // SAFETY: 属性结构正确对齐，预留完整名称空间；名称由独立 NUL 字符串持有。
    let code = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name.as_ptr(),
            properties.as_mut_ptr(),
            EVENT_TRACE_CONTROL_STOP,
        )
    };
    match code {
        // ERROR_WMI_INSTANCE_NOT_FOUND：没有旧会话需要清理。
        ERROR_SUCCESS | 4201 => Ok(()),
        code => Err(format!("清理旧采集会话失败（Win32 错误 {code}）")),
    }
}

/// 诊断日志路径。助手是 `windows_subsystem = "windows"`，没有控制台，
/// 事件只能落到文件里，否则 `--dump-events` 什么都看不到。
fn dump_path() -> &'static PathBuf {
    static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(tm_core::identity::APP_NAME).join("etw-dump.log")
    })
}

pub fn set_dump_events(on: bool) {
    if on {
        if let Some(dir) = dump_path().parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        eprintln!("[etw] 事件诊断日志：{}", dump_path().display());
    }
    DUMP_EVENTS.store(on, Ordering::Relaxed);
}

/// 写一行事件诊断。ETW 回调跑在实时线程上，这里只做一次 append，
/// 且只在 `--dump-events` 打开时调用，不会影响正常运行的性能。
fn dump_event(event_id: u16, pid: u32, size: u64, len: usize, hex: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dump_path())
    {
        let _ = writeln!(
            f,
            "id={event_id} pid={pid} size={size} len={len} bytes={hex}"
        );
    }
}

#[derive(Debug)]
pub enum EtwError {
    /// 启动会话失败，带 Win32 错误码
    Start(u32),
    /// 启用 provider 失败
    Enable(u32),
    /// OpenTraceW 返回无效句柄时，同一线程取得的 Win32 错误码。
    OpenTrace(u32),
    /// 需要管理员权限
    NeedAdmin,
    /// 已经有别的助手在跑（同名 ETW 会话被占用，且管道是通的）
    AlreadyRunning,
}

impl std::fmt::Display for EtwError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start(ERROR_BAD_LENGTH) => write!(
                f,
                "启动 ETW 会话失败（Win32 错误 24 / ERROR_BAD_LENGTH）：会话属性缓冲区长度不兼容，请更新采集助手并导出诊断日志"
            ),
            Self::Start(c) => write!(f, "启动 ETW 会话失败（Win32 错误 {c}）"),
            Self::Enable(c) => write!(f, "启用内核网络 provider 失败（Win32 错误 {c}）"),
            Self::OpenTrace(c) => write!(f, "OpenTraceW 打开实时网络会话失败（Win32 错误 {c}）"),
            Self::NeedAdmin => write!(
                f,
                "需要管理员权限：Windows 只允许提权进程读取「每进程流量」"
            ),
            Self::AlreadyRunning => write!(f, "已有采集助手在运行（ETW 会话与管道都被占用）"),
        }
    }
}

impl std::error::Error for EtwError {}

/// 已订阅网络事件的会话。实时消费者和控制器各自拥有对应的 Windows 句柄。
pub struct EtwSession {
    consumer: NetworkConsumer,
    _controller: TraceController,
}

struct TraceController {
    _instance: crate::instance::InstanceGuard,
    handle: CONTROLTRACE_HANDLE,
}

struct NetworkConsumer {
    handle: PROCESSTRACE_HANDLE,
    // OpenTraceW receives pointers into these allocations. Keep them through CloseTrace.
    _logger_name: Vec<u16>,
    _sink: Arc<Mutex<Aggregator>>,
}

impl EtwSession {
    /// 打开实时消费句柄。随后由 `process` 驱动回调，把网络字节累加进 `sink`。
    pub fn open(sink: Arc<Mutex<Aggregator>>) -> Result<Self, EtwError> {
        // 必须在探测/清理同名会话之前持有跨进程锁。管道忙只表示 UI 已连接，
        // 不能作为助手死亡的依据。Global 与 ETW 会话的机器级作用域一致。
        let instance = crate::instance::InstanceGuard::acquire("Global\\Tramoing-Etw-Owner")
            .map_err(EtwError::Start)?
            .ok_or(EtwError::AlreadyRunning)?;
        let mut logger_name: Vec<u16> = crate::SESSION_NAME.encode_utf16().collect();
        logger_name.push(0);

        let mut props = TraceProperties::new();
        let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
        let mut rc = start_trace(&mut handle, &logger_name, &mut props);

        // 183 = ERROR_ALREADY_EXISTS：同名会话已经存在。两种可能，处理方式相反：
        //   - 管道能连上 → 真有一个助手在跑，本进程没有存在的意义；
        //   - 管道连不上 → 上一个助手被强杀留下的僵尸会话，按名字停掉再重试一次。
        // 以前这里一律当成「启动失败」，日志还提示「请确认管理员权限」，
        // 于是残留会话会让助手永远起不来，用户只能手动 --uninstall。
        const ERROR_ALREADY_EXISTS: u32 = 183;
        if rc == ERROR_ALREADY_EXISTS {
            // 兼容尚未使用互斥锁的旧助手：仅管道明确不存在时才清理残留会话。
            if !matches!(
                crate::pipe::PipeClient::connect(0),
                Err(crate::pipe::PipeError::Connect(2))
            ) {
                return Err(EtwError::AlreadyRunning);
            }
            let mut stop_props = TraceProperties::new();
            // SAFETY: 按名字停会话时 ControlHandle 传 0，名字以 NUL 结尾
            unsafe {
                ControlTraceW(
                    CONTROLTRACE_HANDLE { Value: 0 },
                    logger_name.as_ptr(),
                    stop_props.as_mut_ptr(),
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
            rc = start_trace(&mut handle, &logger_name, &mut props);
        }

        if rc != ERROR_SUCCESS {
            return Err(if rc == ERROR_ACCESS_DENIED {
                EtwError::NeedAdmin
            } else {
                EtwError::Start(rc)
            });
        }

        Self::attach(instance, handle, logger_name, sink)
    }

    fn attach(
        instance: crate::instance::InstanceGuard,
        handle: CONTROLTRACE_HANDLE,
        logger_name: Vec<u16>,
        sink: Arc<Mutex<Aggregator>>,
    ) -> Result<Self, EtwError> {
        // Stop the controller on every subsequent startup error while we still own the mutex.
        let controller = TraceController {
            _instance: instance,
            handle,
        };
        // 订阅内核网络 provider。level=4(Informational)，keyword=0 表示全收。
        // SAFETY: handle 来自 StartTraceW，参数均为只读常量。
        let rc = unsafe {
            EnableTraceEx2(
                handle,
                &PROVIDER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                4,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(EtwError::Enable(rc));
        }

        // Only OpenTraceW determines readiness. There is no thread-start deadline.
        let started = Instant::now();
        log::info!(target: "tramoing::helper", "已启用内核网络事件，正在调用 OpenTraceW");
        let consumer = NetworkConsumer {
            handle: open_consumer_with_retry(
                || open_consumer(&logger_name, &sink),
                std::thread::sleep,
            )?,
            _logger_name: logger_name,
            _sink: sink,
        };
        log::info!(target: "tramoing::helper", "网络 ETW 消费者已打开，耗时 {} ms", started.elapsed().as_millis());
        Ok(Self {
            consumer,
            _controller: controller,
        })
    }

    /// 阻塞到实时会话结束，返回 ProcessTrace 自身的 Win32 状态码。
    pub fn process(&mut self) -> u32 {
        self.consumer.process()
    }
}

impl NetworkConsumer {
    fn process(&mut self) -> u32 {
        // SAFETY: the consumer exclusively owns its handle and callback context for the full call.
        unsafe { ProcessTrace(&self.handle, 1, std::ptr::null(), std::ptr::null()) }
    }
}

impl Drop for NetworkConsumer {
    fn drop(&mut self) {
        let code = unsafe { CloseTrace(self.handle) };
        if !matches!(code, ERROR_SUCCESS | ERROR_CTX_CLOSE_PENDING) {
            log::warn!(target: "tramoing::helper", "CloseTrace 失败（Win32 错误 {code}）");
        }
    }
}

impl Drop for TraceController {
    fn drop(&mut self) {
        let mut properties = TraceProperties::new();
        let code = unsafe {
            ControlTraceW(
                self.handle,
                std::ptr::null(),
                properties.as_mut_ptr(),
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        if !matches!(code, ERROR_SUCCESS | ERROR_WMI_INSTANCE_NOT_FOUND) {
            log::warn!(target: "tramoing::helper", "停止网络 ETW 会话失败（Win32 错误 {code}）");
        }
    }
}

fn open_consumer(
    logger_name: &[u16],
    sink: &Mutex<Aggregator>,
) -> Result<PROCESSTRACE_HANDLE, u32> {
    // SAFETY: 全零对 EVENT_TRACE_LOGFILEW 是合法的初始状态
    let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    logfile.LoggerName = logger_name.as_ptr() as *mut u16;
    // 写入 Copy 类型的 union 字段是安全操作
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(on_event);
    // NetworkConsumer holds the Arc allocation and name until ProcessTrace returns.
    logfile.Context = std::ptr::from_ref(sink).cast_mut().cast::<c_void>();

    let handle = unsafe { OpenTraceW(&mut logfile) };
    if handle.Value == usize::MAX as u64 {
        return Err(unsafe { GetLastError() });
    }
    Ok(handle)
}

fn open_consumer_with_retry(
    mut open: impl FnMut() -> Result<PROCESSTRACE_HANDLE, u32>,
    mut sleep: impl FnMut(Duration),
) -> Result<PROCESSTRACE_HANDLE, EtwError> {
    for delay_ms in [250, 1000, 3000] {
        match open() {
            Err(code)
                if matches!(
                    code,
                    ERROR_BUSY
                        | ERROR_NOT_READY
                        | ERROR_RETRY
                        | ERROR_WMI_INSTANCE_NOT_FOUND
                        | ERROR_WMI_TRY_AGAIN
                ) =>
            {
                log::warn!(target: "tramoing::helper", "OpenTraceW 暂不可用（Win32 错误 {code}），{delay_ms} ms 后重试");
                sleep(Duration::from_millis(delay_ms));
            }
            result => return result.map_err(EtwError::OpenTrace),
        }
    }
    open().map_err(EtwError::OpenTrace)
}

/// ETW 回调。跑在系统的实时线程上，做的事越少越好。
unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = &*record;
    let event_id = rec.EventHeader.EventDescriptor.Id;
    let len = rec.UserDataLength as usize;

    let data = if rec.UserData.is_null() {
        &[][..]
    } else {
        std::slice::from_raw_parts(rec.UserData as *const u8, len)
    };
    if DUMP_EVENTS.load(Ordering::Relaxed) && data.len() >= 8 {
        let pid = u32::from_le_bytes(data[..4].try_into().unwrap());
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as u64;
        let hex = data
            .iter()
            .take(24)
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        dump_event(event_id, pid, size, len, &hex);
    }
    let version = rec.EventHeader.EventDescriptor.Version;
    let event = match decode_event_checked(event_id, version, data) {
        Ok(Some(event)) => event,
        Ok(None) => return,
        Err(error) => {
            // ProcessTrace may also deliver its own session metadata. Unknown
            // IDs are actionable only when they came from our network provider.
            let provider = &rec.EventHeader.ProviderId;
            if error == DecodeError::UnknownEvent
                && !(provider.data1 == PROVIDER.data1
                    && provider.data2 == PROVIDER.data2
                    && provider.data3 == PROVIDER.data3
                    && provider.data4 == PROVIDER.data4)
            {
                return;
            }
            LAST_REJECTED_DESCRIPTOR.store(
                (u64::from(event_id) << 8) | u64::from(version),
                Ordering::Relaxed,
            );
            match error {
                DecodeError::UnsupportedVersion => &UNSUPPORTED_VERSIONS,
                DecodeError::Truncated => &MALFORMED_EVENTS,
                DecodeError::UnknownEvent => &UNKNOWN_EVENTS,
            }
            .fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    if let Some(sink) = (rec.UserContext as *const Mutex<Aggregator>).as_ref() {
        // The publisher drains only in-memory counters under this short lock.
        // try_lock would drop valid bytes during ordinary publication contention.
        let mut agg = sink.lock().unwrap_or_else(|error| {
            if !POISON_REPORTED.swap(true, Ordering::Relaxed) {
                log::warn!(target: "tramoing::helper", "恢复已中毒的 ETW 累计器锁");
            }
            error.into_inner()
        });
        agg.add(event.pid, event.dir, event.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Etw::{
        EventRegister, EventUnregister, StartTraceW, EVENT_TRACE_CONTROL_QUERY,
        EVENT_TRACE_FILE_MODE_SEQUENTIAL, EVENT_TRACE_PRIVATE_IN_PROC,
        EVENT_TRACE_PRIVATE_LOGGER_MODE,
    };

    #[test]
    fn native_properties_support_private_session_query_and_stop() {
        // Private in-process sessions exercise the actual Windows property
        // marshalling without elevation or touching the installed collector.
        let provider = windows_sys::core::GUID::from_u128(0x9a2daa45_f5cf_4308_839c_3110b87b9435);
        let name: Vec<u16> = "Tramoing-Properties-Test"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut registration = 0;
        assert_eq!(
            unsafe { EventRegister(&provider, None, std::ptr::null(), &mut registration) },
            ERROR_SUCCESS
        );
        struct Registration(i64);
        impl Drop for Registration {
            fn drop(&mut self) {
                unsafe { EventUnregister(self.0) };
            }
        }
        let _registration = Registration(registration as i64);

        let mut properties = TraceProperties::new();
        properties.properties.Wnode.Guid = provider;
        properties.properties.LogFileMode = EVENT_TRACE_PRIVATE_LOGGER_MODE
            | EVENT_TRACE_PRIVATE_IN_PROC
            | EVENT_TRACE_FILE_MODE_SEQUENTIAL;
        let directory = tempfile::tempdir().unwrap();
        let file_name: Vec<u16> = directory
            .path()
            .join("private.etl")
            .to_str()
            .unwrap()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        properties.log_file_name[..file_name.len()].copy_from_slice(&file_name);
        properties.properties.LogFileNameOffset =
            std::mem::offset_of!(TraceProperties, log_file_name) as u32;
        let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
        let rc = unsafe { StartTraceW(&mut handle, name.as_ptr(), properties.as_mut_ptr()) };
        assert_eq!(rc, ERROR_SUCCESS, "private StartTraceW: {rc}");

        struct Session(CONTROLTRACE_HANDLE);
        impl Drop for Session {
            fn drop(&mut self) {
                let mut properties = TraceProperties::new();
                unsafe {
                    ControlTraceW(
                        self.0,
                        std::ptr::null(),
                        properties.as_mut_ptr(),
                        EVENT_TRACE_CONTROL_STOP,
                    );
                }
            }
        }
        let session = Session(handle);
        let mut queried = TraceProperties::new();
        let rc = unsafe {
            ControlTraceW(
                session.0,
                std::ptr::null(),
                queried.as_mut_ptr(),
                EVENT_TRACE_CONTROL_QUERY,
            )
        };
        assert_eq!(rc, ERROR_SUCCESS, "private ControlTraceW query: {rc}");
        assert_eq!(&queried.logger_name[..name.len()], name.as_slice());
        // Stop must also have enough space for the system's output properties.
        let rc = unsafe {
            ControlTraceW(
                session.0,
                std::ptr::null(),
                queried.as_mut_ptr(),
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        assert_eq!(rc, ERROR_SUCCESS, "private ControlTraceW stop: {rc}");
        std::mem::forget(session);
    }

    #[test]
    fn callback_recovers_poison_without_losing_the_next_event() {
        let sink = Mutex::new(Aggregator::new());
        let _ = std::panic::catch_unwind(|| {
            let _guard = sink.lock().unwrap();
            panic!("inject a poisoned accumulator");
        });
        let mut payload = [0u8; 20];
        payload[..4].copy_from_slice(&42u32.to_le_bytes());
        payload[4..8].copy_from_slice(&123u32.to_le_bytes());
        payload[8..16].copy_from_slice(&[192, 0, 2, 2, 192, 0, 2, 1]);
        let mut record: EVENT_RECORD = unsafe { std::mem::zeroed() };
        record.EventHeader.EventDescriptor.Id = 10;
        record.UserContext = std::ptr::from_ref(&sink).cast_mut().cast();
        record.UserData = payload.as_mut_ptr().cast();
        record.UserDataLength = payload.len() as u16;
        unsafe { on_event(&mut record) };
        assert_eq!(
            sink.lock()
                .unwrap_or_else(|error| error.into_inner())
                .total(),
            (0, 123)
        );
    }

    #[test]
    fn bad_length_identifies_a_buffer_failure_instead_of_missing_privileges() {
        let message = EtwError::Start(ERROR_BAD_LENGTH).to_string();
        assert!(message.contains("24 / ERROR_BAD_LENGTH"));
        assert!(message.contains("缓冲区"));
        assert!(!message.contains("管理员"));
        assert!(EtwError::NeedAdmin.to_string().contains("管理员"));
    }

    #[test]
    fn open_consumer_retries_until_the_session_is_ready() {
        let mut results = [
            Err(ERROR_WMI_INSTANCE_NOT_FOUND),
            Err(ERROR_NOT_READY),
            Ok(PROCESSTRACE_HANDLE { Value: 42 }),
        ]
        .into_iter();
        let mut delays = Vec::new();
        let handle =
            open_consumer_with_retry(|| results.next().unwrap(), |delay| delays.push(delay))
                .unwrap();
        assert_eq!(handle.Value, 42);
        assert_eq!(delays, [Duration::from_millis(250), Duration::from_secs(1)]);
    }

    #[test]
    fn open_consumer_keeps_the_final_native_error_and_bounds_retries() {
        let mut attempts = 0;
        let result = open_consumer_with_retry(
            || {
                attempts += 1;
                Err(ERROR_BUSY)
            },
            |_| {},
        );
        assert!(matches!(result, Err(EtwError::OpenTrace(ERROR_BUSY))));
        assert_eq!(attempts, 4);

        let result = open_consumer_with_retry(
            || Err(ERROR_ACCESS_DENIED),
            |_| panic!("permanent error was retried"),
        );
        let Err(error) = result else {
            panic!("failed OpenTraceW reported ready")
        };
        assert!(matches!(error, EtwError::OpenTrace(ERROR_ACCESS_DENIED)));
        assert!(error.to_string().contains("OpenTraceW"));
        assert!(error.to_string().contains("Win32 错误 5"));
    }

    #[test]
    #[ignore = "requires administrator; starts only the isolated Tramoing-Etw-Verification session"]
    fn native_realtime_session_restarts_after_control_overwrites_properties() {
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::ERROR_WMI_INSTANCE_NOT_FOUND;
        use windows_sys::Win32::System::Diagnostics::Etw::{
            EventWrite, EVENT_DATA_DESCRIPTOR, EVENT_DATA_DESCRIPTOR_0, EVENT_DESCRIPTOR,
        };

        let process = std::process::id();
        let logger = format!("Tramoing-Etw-Verification-{process}");
        let name: Vec<u16> = logger.encode_utf16().chain(Some(0)).collect();
        let owner = format!("Local\\{logger}-Owner");
        let provider = windows_sys::core::GUID::from_u128(
            0x5d3393de_fcf3_4ca6_8a5b_557e00000000 | u128::from(process),
        );
        struct Registration(i64);
        impl Drop for Registration {
            fn drop(&mut self) {
                unsafe { EventUnregister(self.0) };
            }
        }
        let mut registration = 0;
        let rc = unsafe { EventRegister(&provider, None, std::ptr::null(), &mut registration) };
        assert_eq!(rc, ERROR_SUCCESS, "register test provider: {rc}");
        let registration = Registration(registration as i64);

        // Emit a version-0 IPv4 send from our own provider. The reserved test
        // addresses are only ETW payload bytes; no socket or external traffic is needed.
        let marker_pid = 0xfedc_ba91u32;
        let marker_bytes = 1234u32;
        let event = EVENT_DESCRIPTOR {
            Id: 42,
            Version: 0,
            Channel: 0,
            Level: 4,
            Opcode: 0,
            Task: 0,
            Keyword: 0,
        };
        let mut payload = [0u8; 20];
        payload[..4].copy_from_slice(&marker_pid.to_le_bytes());
        payload[4..8].copy_from_slice(&marker_bytes.to_le_bytes());
        payload[8..16].copy_from_slice(&[192, 0, 2, 2, 192, 0, 2, 1]);
        let data = EVENT_DATA_DESCRIPTOR {
            Ptr: payload.as_ptr() as u64,
            Size: payload.len() as u32,
            Anonymous: EVENT_DATA_DESCRIPTOR_0 { Reserved: 0 },
        };

        let mut properties = TraceProperties::new();
        for cycle in 1..=2 {
            let instance = crate::instance::InstanceGuard::acquire(&owner)
                .unwrap()
                .expect("verification session owner");
            let sink = Arc::new(Mutex::new(Aggregator::new()));
            let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
            let rc = start_trace(&mut handle, &name, &mut properties);
            assert_eq!(rc, ERROR_SUCCESS, "cycle {cycle} StartTraceW: {rc}");
            let EtwSession {
                _controller: controller,
                mut consumer,
            } = EtwSession::attach(instance, handle, name.clone(), sink.clone())
                .unwrap_or_else(|error| panic!("cycle {cycle} consumer startup: {error}"));
            let worker = std::thread::spawn(move || {
                // Leave the opened consumer idle past the old five-second deadline on restart.
                if cycle == 2 {
                    std::thread::sleep(Duration::from_secs(6));
                }
                consumer.process()
            });
            let rc = unsafe {
                EnableTraceEx2(
                    handle,
                    &provider,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    event.Level,
                    0,
                    0,
                    10_000,
                    std::ptr::null(),
                )
            };
            assert_eq!(
                rc, ERROR_SUCCESS,
                "cycle {cycle} enable test provider: {rc}"
            );

            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if worker.is_finished() {
                    let rc = worker.join().expect("ProcessTrace worker panicked");
                    panic!("cycle {cycle} ProcessTrace returned before teardown: {rc}");
                }
                let rc = unsafe { EventWrite(registration.0, &event, 1, &data) };
                assert_eq!(rc, ERROR_SUCCESS, "cycle {cycle} EventWrite: {rc}");
                let frame = sink.lock().unwrap().snapshot_with(|_| String::new());
                if frame
                    .procs
                    .iter()
                    .any(|entry| entry.pid == marker_pid && entry.tx >= u64::from(marker_bytes))
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "cycle {cycle} never received the test event"
                );
                std::thread::sleep(Duration::from_millis(100));
            }

            // Exercise the next start with properties overwritten by Windows.
            properties = TraceProperties::new();
            let rc = unsafe {
                ControlTraceW(
                    handle,
                    std::ptr::null(),
                    properties.as_mut_ptr(),
                    EVENT_TRACE_CONTROL_QUERY,
                )
            };
            assert_eq!(rc, ERROR_SUCCESS, "cycle {cycle} query live session: {rc}");
            assert_eq!(&properties.logger_name[..name.len()], &name);

            drop(controller);
            let deadline = Instant::now() + Duration::from_secs(20);
            while !worker.is_finished() {
                assert!(
                    Instant::now() < deadline,
                    "cycle {cycle} ProcessTrace did not return after stopping the session"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            let rc = worker.join().expect("ProcessTrace worker panicked");
            assert_eq!(rc, ERROR_SUCCESS, "cycle {cycle} ProcessTrace: {rc}");
            let mut probe = TraceProperties::new();
            let rc = unsafe {
                ControlTraceW(
                    CONTROLTRACE_HANDLE { Value: 0 },
                    name.as_ptr(),
                    probe.as_mut_ptr(),
                    EVENT_TRACE_CONTROL_QUERY,
                )
            };
            assert_eq!(
                rc, ERROR_WMI_INSTANCE_NOT_FOUND,
                "cycle {cycle} session cleanup: {rc}"
            );
        }
    }
}
