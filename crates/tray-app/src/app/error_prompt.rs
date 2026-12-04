//! Optional diagnostics prompts own the panel only when they opened it.
use super::*;
use crate::error_dialog::{Action, Prompt};
use tm_diagnostics::ErrorNotice;

#[derive(Default)]
pub(super) struct State {
    pub prompt: Option<Prompt>,
    opened_panel: bool,
}

impl State {
    /// Return true only for a new prompt, never for an empty poll or an append.
    pub fn receive(&mut self, errors: Vec<ErrorNotice>, panel_visible: bool) -> bool {
        if errors.is_empty() {
            return false;
        }
        if let Some(prompt) = &mut self.prompt {
            prompt.append(errors);
            return false;
        }
        self.prompt = Some(Prompt::new(errors));
        self.opened_panel = !panel_visible;
        true
    }

    /// The caller parks the host only when it was opened for this prompt.
    pub fn dismiss(&mut self) -> bool {
        let had_prompt = self.prompt.take().is_some();
        std::mem::take(&mut self.opened_panel) && had_prompt
    }
}

impl App {
    pub(super) fn poll_error_prompt(&mut self, ctx: &egui::Context) {
        let errors = tm_diagnostics::take_errors();
        if self.error_prompt.receive(errors, self.visible) {
            if self.diagnostics_job.is_none() {
                self.diagnostics_result = None;
            }
            self.reveal_panel_for_prompt(ctx);
        }
    }

    fn dismiss_error_prompt(&mut self, ctx: &egui::Context) {
        if self.error_prompt.dismiss() {
            // Dismissal must work even if the OS denied the automatic Focus
            // request. Waiting for a future focus-loss event strands the panel.
            self.show_on_start = false;
            self.close(ctx);
        }
    }

    pub(super) fn show_error_prompt(&mut self, ctx: &egui::Context, p: &Palette, lang: Lang) {
        let Some(prompt) = &mut self.error_prompt.prompt else {
            return;
        };
        prompt.observe_sampler(
            self.latest
                .as_ref()
                .and_then(|snapshot| snapshot.published_at),
            self.latest
                .as_ref()
                .is_some_and(|snapshot| snapshot.error.is_none()),
        );
        let busy = self.diagnostics_job.is_some();
        #[cfg(debug_assertions)]
        let busy = busy || crate::ui_capture::diagnostics_busy();
        match prompt.show(ctx, p, lang, busy, self.diagnostics_result.as_ref()) {
            Action::None => {}
            Action::Export => self.export_diagnostics(ctx),
            Action::Dismiss => self.dismiss_error_prompt(ctx),
            Action::Reveal => {
                if let Some(Ok(path)) = &self.diagnostics_result {
                    match crate::diagnostics::reveal(path) {
                        Ok(()) => self.dismiss_error_prompt(ctx),
                        Err(error) => {
                            log::error!(target: "tramoing::diagnostics", "打开报告位置失败：{error}");
                            self.diagnostics_result = Some(Err(error));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(message: &str) -> Vec<ErrorNotice> {
        vec![ErrorNotice {
            target: "tramoing::sampler".into(),
            message: message.into(),
        }]
    }

    #[test]
    fn background_error_owns_the_panel_until_dismissed_without_needing_focus() {
        let mut state = State::default();
        assert!(state.receive(notice("offline"), false));
        assert!(!state.receive(Vec::new(), true));
        assert!(!state.receive(notice("second failure"), true));
        assert!(state
            .prompt
            .as_ref()
            .unwrap()
            .context()
            .contains("second failure"));
        assert!(
            state.dismiss(),
            "dismissal must also park the automatically opened host"
        );
        assert!(state.prompt.is_none());
        // Subsequent timer polls (including export completion) must not reopen it.
        assert!(!state.receive(Vec::new(), false));
        assert!(!state.dismiss());
        assert!(state.receive(notice("new incident"), false));
        assert!(state.dismiss());
    }

    #[test]
    fn dismissal_does_not_cancel_export_or_reopen_when_it_finishes() {
        let (release, wait) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let job = crate::export::ExportJob::start(
            move || {
                wait.recv().unwrap();
                "saved report"
            },
            move || {
                finished.send(()).unwrap();
            },
        )
        .unwrap();
        let mut state = State::default();
        state.receive(notice("offline"), false);
        assert!(state.dismiss());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(job.try_result().unwrap(), "saved report");
        assert!(!state.receive(Vec::new(), false));
        assert!(state.prompt.is_none());
    }

    #[test]
    fn dismissing_an_error_in_a_user_opened_panel_keeps_that_panel() {
        let mut state = State::default();
        assert!(state.receive(notice("offline"), true));
        assert!(!state.receive(notice("disk full"), true));
        assert!(!state.dismiss());
        assert!(state.prompt.is_none());
        assert!(!state.receive(Vec::new(), false));
    }
}
