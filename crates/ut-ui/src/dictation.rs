//! Dictation as the desktop sees it: shortcut, overlay and text insertion.

use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::Task;
use tokio::sync::mpsc::UnboundedSender;
use ut_core::dictation_activation::{
    ActivationMode, DictationActivation, effective_insertion_mode,
};
use ut_core::settings::Settings;
use ut_infra::controller::{AppController, DictationEvent, DictationEvents};
use ut_infra::portal_dictation::{InjectorEvent, PortalHub, PortalShortcutEvent, TextInjector};

use crate::dictation_overlay::{DictationOverlay, OverlayText};
use crate::state::Message;

const ERROR_VISIBLE: Duration = Duration::from_secs(4);
/// A dictation started this soon after another one goes on with the same text.
const CONTINUES_WITHIN: Duration = Duration::from_secs(10);

pub struct DictationUi {
    pub hub: Option<Arc<PortalHub>>,
    injector: Option<TextInjector>,
    injector_events: UnboundedSender<InjectorEvent>,
    events: DictationEvents,
    activation: DictationActivation,
    overlay: Option<DictationOverlay>,
    /// Tells an error message still on screen from the overlay of a newer dictation.
    overlay_seq: u64,
    insert_live: bool,
    /// The next fragment follows text already dictated.
    continues: bool,
    inserted_at: Option<Instant>,
    /// Text handed to the injector and not reported back yet.
    inserting: bool,
}

impl DictationUi {
    pub fn new(
        settings: &Settings,
        events: DictationEvents,
        injector_events: UnboundedSender<InjectorEvent>,
    ) -> Self {
        Self {
            hub: None,
            injector: None,
            injector_events,
            events,
            activation: DictationActivation::new(activation_mode(settings)),
            overlay: None,
            overlay_seq: 0,
            insert_live: false,
            continues: false,
            inserted_at: None,
            inserting: false,
        }
    }

    /// Must run inside the async runtime: the injector owns a background worker.
    pub fn attach(&mut self, hub: Arc<PortalHub>) {
        self.injector = Some(TextInjector::spawn(
            Arc::clone(&hub),
            self.injector_events.clone(),
        ));
        self.hub = Some(hub);
    }

    pub fn settings_changed(&mut self, settings: &Settings, ctrl: &AppController) {
        if self.activation.set_mode(activation_mode(settings)) {
            ctrl.finish_dictation();
        }
    }

    pub fn abort(&mut self, ctrl: &AppController) {
        self.activation.cancel();
        self.overlay = None;
        ctrl.abort_dictation();
    }

    pub fn shortcut(
        &mut self,
        event: &PortalShortcutEvent,
        ctrl: &Arc<AppController>,
    ) -> Result<(), String> {
        let pressed = matches!(event, PortalShortcutEvent::Pressed);
        if let Some(injector) = &self.injector {
            injector.set_shortcut_held(pressed);
        }
        let changed = match event {
            PortalShortcutEvent::Pressed => self.activation.press(),
            PortalShortcutEvent::Released => self.activation.release(),
            PortalShortcutEvent::Lost => {
                // The release of a pending press will never come.
                let was_active = self.activation.snapshot().active;
                self.activation.cancel();
                was_active
            }
        };
        if !changed {
            return Ok(());
        }
        if !self.activation.snapshot().active {
            ctrl.finish_dictation();
            return Ok(());
        }
        if self.injector.is_none() {
            self.activation.cancel();
            return Err("Dettatura: il desktop non permette di inserire testo.".to_string());
        }
        ctrl.start_dictation(self.events.clone()).inspect_err(|_| {
            self.activation.cancel();
        })
    }

    pub fn event(&mut self, event: DictationEvent, ctrl: &AppController) -> Task<Message> {
        match event {
            DictationEvent::Starting => {
                let settings = ctrl.settings();
                self.insert_live = effective_insertion_mode(
                    activation_mode(&settings),
                    &settings.dictation_insertion_mode,
                ) == "live";
                self.continues = self.inserting
                    || self
                        .inserted_at
                        .is_some_and(|at| at.elapsed() < CONTINUES_WITHIN);
                if let Some(injector) = &self.injector {
                    injector.begin_session();
                }
                self.show(OverlayText::status("Avvio…"));
            }
            DictationEvent::Listening => self.show(OverlayText::status("Sto ascoltando…")),
            DictationEvent::Finalizing => self.show(OverlayText::status("Completo il testo…")),
            DictationEvent::Pending(text) => {
                if !text.is_empty() {
                    self.show(OverlayText::preview(&text));
                }
            }
            DictationEvent::Committed(text) => {
                if self.insert_live {
                    self.insert(&text);
                }
            }
            DictationEvent::Final(text) => {
                if !self.insert_live {
                    self.insert(&text);
                }
            }
            DictationEvent::Idle => {
                if !self
                    .overlay
                    .as_ref()
                    .is_some_and(DictationOverlay::is_error)
                {
                    self.overlay = None;
                }
            }
            DictationEvent::Error(message) => {
                self.activation.cancel();
                return self.show_error(&message);
            }
        }
        Task::none()
    }

    pub fn inserted(&mut self) {
        self.inserting = false;
        self.inserted_at = Some(Instant::now());
    }

    /// The last text was not inserted: the next one does not follow it.
    pub fn insertion_failed(&mut self, message: &str) -> Task<Message> {
        self.inserting = false;
        self.inserted_at = None;
        self.continues = false;
        self.show_error(message)
    }

    pub fn show_error(&mut self, message: &str) -> Task<Message> {
        self.show(OverlayText::error(message));
        let seq = self.overlay_seq;
        Task::future(async move {
            tokio::time::sleep(ERROR_VISIBLE).await;
            Message::OverlayExpired(seq)
        })
    }

    pub fn overlay_expired(&mut self, seq: u64) {
        if seq == self.overlay_seq {
            self.overlay = None;
        }
    }

    pub fn close(&mut self) {
        self.overlay = None;
        self.injector = None;
    }

    fn show(&mut self, text: OverlayText) {
        self.overlay_seq += 1;
        self.overlay
            .get_or_insert_with(DictationOverlay::show)
            .set_text(text);
    }

    fn insert(&mut self, text: &str) {
        let Some(fragment) = fragment(text, self.continues) else {
            return;
        };
        self.continues = true;
        if let Some(injector) = &self.injector {
            self.inserting = true;
            injector.insert(&fragment);
        }
    }
}

fn activation_mode(settings: &Settings) -> ActivationMode {
    ActivationMode::parse(&settings.dictation_activation_mode).unwrap_or(ActivationMode::PushToTalk)
}

/// Text to insert after what was already dictated; punctuation sticks to the previous word.
fn fragment(text: &str, continues: bool) -> Option<String> {
    let text = text.trim();
    let first = text.chars().next()?;
    Some(if continues && !".,;:!?)]}»".contains(first) {
        format!(" {text}")
    } else {
        text.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::fragment;

    #[test]
    fn fragments_are_joined_like_written_text() {
        assert_eq!(fragment("  ", true), None);
        assert_eq!(fragment(" ciao ", false).unwrap(), "ciao");
        assert_eq!(fragment("mondo", true).unwrap(), " mondo");
        assert_eq!(fragment(", mondo", true).unwrap(), ", mondo");
        assert_eq!(fragment("», disse", true).unwrap(), "», disse");
        assert_eq!(fragment("(forse)", true).unwrap(), " (forse)");
    }
}
