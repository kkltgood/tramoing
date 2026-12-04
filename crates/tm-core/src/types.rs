//! 领域类型：采样输入与应用维度速率快照。

use std::fmt;

/// 应用标识，归并键。
///
/// macOS 优先用最外层 `.app` 的路径，取不到回退到可执行路径或进程名；
/// Windows 用可执行文件的完整路径。用它归并，Chrome 的几十个 Renderer
/// 才会在列表里合成一行，而不是刷屏。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AppKey(pub String);

impl AppKey {
    pub fn new(s: impl Into<String>) -> Self {
        AppKey(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for AppKey {
    fn from(s: &str) -> Self {
        AppKey(s.to_owned())
    }
}

/// 一次采样中某个进程的网络计数器**绝对值**（累计，非增量）。
/// 速率由 [`crate::RateCalculator`] 对两次采样做差分得到。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcSample {
    pub pid: u32,
    pub app: AppKey,
    /// 累计接收字节
    pub rx_total: u64,
    /// 累计发送字节
    pub tx_total: u64,
}

impl ProcSample {
    pub fn new(pid: u32, app: impl Into<AppKey>, rx_total: u64, tx_total: u64) -> Self {
        Self {
            pid,
            app: app.into(),
            rx_total,
            tx_total,
        }
    }
}

/// 聚合到应用维度后的速率快照，UI 只消费这个。
#[derive(Debug, Clone, PartialEq)]
pub struct AppRate {
    pub app: AppKey,
    /// 接收速率，字节/秒
    pub rx_bps: f64,
    /// 发送速率，字节/秒
    pub tx_bps: f64,
    /// 进程启动以来累计接收
    pub rx_session: u64,
    /// 进程启动以来累计发送
    pub tx_session: u64,
}

impl AppRate {
    pub fn total_bps(&self) -> f64 {
        self.rx_bps + self.tx_bps
    }

    pub fn session_total(&self) -> u64 {
        self.rx_session.saturating_add(self.tx_session)
    }
}

/// 把字节/秒格式化成菜单栏能塞下的短字符串。
pub fn format_speed(bps: f64) -> String {
    if !bps.is_finite() || bps < 1.0 {
        return "0".to_owned();
    }
    if bps < 999.5 {
        return format!("{bps:.0} B/s");
    }
    let (value, unit, decimals) = scaled_bytes(bps);
    format!("{value:.decimals$} {unit}/s")
}

/// 是否是「系统服务」：待在自己目录里、没有 `.app` 外壳的可执行文件。
///
/// ```text
/// /usr/sbin/mDNSResponder   -> true
/// /usr/libexec/netbiosd     -> true
/// /System/Library/...       -> true
/// /System/Applications/Finder.app -> false（是 app，有自己的图标）
/// /opt/homebrew/bin/node    -> false（用户装的东西，不是系统的一部分）
/// ```
///
/// 这类进程 macOS 从来没给它们画过图标 —— Finder、活动监视器里也是一片空白，
/// `NSWorkspace` 更是只能从 `.app` 里取图。列表里统一发一只齿轮，比首字母色块
/// 更能说明「这行不是某个 app，是系统在跑的服务」。
///
/// 判断只看路径前缀，不看进程名：`mDNSResponder` 这种名字换个目录就未必是系统进程，
/// 而 `/usr/sbin` 下的东西一定是。`/usr/bin` 不算 —— 那是用户随手敲的 CLI（`curl`、
/// `ssh`），把它们全画成齿轮反而淹没了真正的后台服务。
pub fn is_system_service(key: &str) -> bool {
    /// 系统守护进程住的目录。macOS 的 launchd 从这几处拉起后台服务。
    const DIRS: [&str; 4] = ["/usr/sbin/", "/usr/libexec/", "/sbin/", "/System/Library/"];

    !key.ends_with(".app") && DIRS.iter().any(|d| key.starts_with(d))
}

/// 从归并键里取展示名。
///
/// ```text
/// /Applications/Google Chrome.app  -> Google Chrome
/// C:\Program Files\X\chrome.exe    -> chrome
/// com.docker.backend               -> com.docker.backend（不动）
/// ```
///
/// 只剥掉 `.app` / `.exe` 两种确定的后缀，不按最后一个点切 ——
/// 否则 `com.docker.backend` 会被错切成 `com`。
pub fn pretty_name(key: &str) -> String {
    let base = key
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(key);
    let stem = base
        .strip_suffix(".app")
        .or_else(|| base.strip_suffix(".exe"))
        .unwrap_or(base);
    if stem.is_empty() {
        key.to_owned()
    } else {
        stem.to_owned()
    }
}

/// 把累计字节格式化成 "1.24 GB" 这种。
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let (value, unit, decimals) = scaled_bytes(bytes as f64);
    format!("{value:.decimals$} {unit}")
}

fn scaled_bytes(bytes: f64) -> (f64, &'static str, usize) {
    let mut value = bytes / 1024.0;
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    for (index, unit) in units.into_iter().enumerate() {
        if value < 1024.0 || index == units.len() - 1 {
            return (value, unit, if index < 2 { 1 } else { 2 });
        }
        value /= 1024.0;
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_speed_scales() {
        assert_eq!(format_speed(0.0), "0");
        assert_eq!(format_speed(999.0), "999 B/s");
        assert_eq!(format_speed(999.5), "1.0 KB/s");
        assert_eq!(format_speed(1023.9), "1.0 KB/s");
        assert_eq!(format_speed(f64::NAN), "0");
        assert_eq!(format_speed(5.0 * 1024_f64.powi(4)), "5.00 TB/s");
        assert_eq!(format_speed(1536.0), "1.5 KB/s");
        assert_eq!(format_speed(2.5 * 1024.0 * 1024.0), "2.5 MB/s");
    }

    #[test]
    fn format_bytes_scales() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(5 * 1024_u64.pow(4)), "5.00 TB");
        assert_eq!(format_bytes(2 * 1024_u64.pow(5)), "2.00 PB");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn pretty_name_strips_bundle_and_exe() {
        assert_eq!(
            pretty_name("/Applications/Google Chrome.app"),
            "Google Chrome"
        );
        assert_eq!(pretty_name(r"C:\Program Files\Google\chrome.exe"), "chrome");
        assert_eq!(pretty_name("mDNSResponder"), "mDNSResponder");
        // 带点的进程名不能被切
        assert_eq!(pretty_name("com.docker.backend"), "com.docker.backend");
    }

    #[test]
    fn system_services_are_recognized_by_path() {
        assert!(is_system_service("/usr/sbin/mDNSResponder"));
        assert!(is_system_service("/usr/libexec/netbiosd"));
        assert!(is_system_service("/System/Library/CoreServices/foo"));
    }

    #[test]
    fn apps_and_user_binaries_are_not_system_services() {
        // `/System/` 下面也有 app，它们有真图标，不能吃掉
        assert!(!is_system_service(
            "/System/Applications/Utilities/Terminal.app"
        ));
        assert!(!is_system_service("/Applications/Google Chrome.app"));
        // 用户装的 / 敲的
        assert!(!is_system_service("/opt/homebrew/bin/node"));
        assert!(!is_system_service("/usr/bin/curl"));
        // 只拿到名字时无法判断，宁可退回首字母块也不要张冠李戴
        assert!(!is_system_service("mDNSResponder"));
        assert!(!is_system_service("pid 2043"));
    }
}
