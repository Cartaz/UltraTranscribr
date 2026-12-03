//! Canonical dictation activation state machine matching `core/dictation_activation.py`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationMode {
    PushToTalk,
    Toggle,
}

impl ActivationMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "push_to_talk" => Ok(Self::PushToTalk),
            "toggle" => Ok(Self::Toggle),
            _ => Err(format!("modalità attivazione dettatura non valida: {raw}")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PushToTalk => "push_to_talk",
            Self::Toggle => "toggle",
        }
    }
}

/// Effective insertion mode: Push-to-Talk ALWAYS forces `final` (never `live` while Meta is held).
pub fn effective_insertion_mode(
    activation_mode: ActivationMode,
    requested_insertion: &str,
) -> &'static str {
    if activation_mode == ActivationMode::PushToTalk {
        return "final";
    }
    if requested_insertion.trim().eq_ignore_ascii_case("final") {
        "final"
    } else {
        "live"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationSnapshot {
    pub mode: ActivationMode,
    pub active: bool,
    pub pressed: bool,
    pub closed: bool,
}

#[derive(Debug, Clone)]
pub struct DictationActivation {
    mode: ActivationMode,
    active: bool,
    pressed: bool,
    closed: bool,
}

impl DictationActivation {
    pub fn new(mode: ActivationMode) -> Self {
        Self {
            mode,
            active: false,
            pressed: false,
            closed: false,
        }
    }

    pub fn snapshot(&self) -> ActivationSnapshot {
        ActivationSnapshot {
            mode: self.mode,
            active: self.active,
            pressed: self.pressed,
            closed: self.closed,
        }
    }

    pub fn set_mode(&mut self, mode: ActivationMode) -> bool {
        if self.closed || self.mode == mode {
            return false;
        }
        self.mode = mode;
        self.pressed = false;
        if self.active {
            self.active = false;
            true
        } else {
            false
        }
    }

    /// Returns `true` when `active` changed.
    pub fn press(&mut self) -> bool {
        if self.closed || self.pressed {
            return false;
        }
        self.pressed = true;
        match self.mode {
            ActivationMode::Toggle => {
                self.active = !self.active;
                true
            }
            ActivationMode::PushToTalk => {
                if !self.active {
                    self.active = true;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Returns `true` when `active` changed.
    pub fn release(&mut self) -> bool {
        if self.closed || !self.pressed {
            return false;
        }
        self.pressed = false;
        if self.mode == ActivationMode::PushToTalk && self.active {
            self.active = false;
            true
        } else {
            false
        }
    }

    pub fn cancel(&mut self) -> bool {
        if self.closed {
            return false;
        }
        self.pressed = false;
        if self.active {
            self.active = false;
            true
        } else {
            false
        }
    }

    pub fn shutdown(&mut self) {
        self.closed = true;
        self.pressed = false;
        self.active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_to_talk_forces_final_and_releases_active() {
        assert_eq!(
            effective_insertion_mode(ActivationMode::PushToTalk, "live"),
            "final"
        );
        assert_eq!(
            effective_insertion_mode(ActivationMode::Toggle, "live"),
            "live"
        );

        let mut act = DictationActivation::new(ActivationMode::PushToTalk);
        assert!(act.press());
        assert!(act.snapshot().active);
        assert!(!act.press()); // duplicate press ignored
        assert!(act.release());
        assert!(!act.snapshot().active);
    }

    #[test]
    fn toggle_flips_on_press_only() {
        let mut act = DictationActivation::new(ActivationMode::Toggle);
        assert!(act.press());
        assert!(act.snapshot().active);
        assert!(!act.release());
        assert!(act.snapshot().active);
        assert!(act.press());
        assert!(!act.snapshot().active);
    }
}
