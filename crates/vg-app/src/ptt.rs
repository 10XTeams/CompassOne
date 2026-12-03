//! Push-to-talk state machine (GUI-independent, easy to unit test). The default key is Space, but another key can be configured:
//! - Quick tap (< threshold) -> the key's original function (Space is a space), sent on release
//! - Hold (>= threshold) -> start recording, stop on release
//! - All system key repeats while held are swallowed

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttAction {
    /// Do nothing (the event was swallowed)
    None,
    StartRecording,
    StopRecording,
    /// A normal tap: send the key's original keystroke to the terminal (Space -> space)
    TypeSpace,
}

#[derive(Debug, Default)]
pub struct PushToTalk {
    pressed_at: Option<Instant>,
    holding: bool,
}

impl PushToTalk {
    #[cfg(test)]
    pub fn is_holding(&self) -> bool {
        self.holding
    }

    pub fn is_pending(&self) -> bool {
        self.pressed_at.is_some() && !self.holding
    }

    pub fn key_down(&mut self, now: Instant) {
        if self.pressed_at.is_none() && !self.holding {
            self.pressed_at = Some(now);
        }
    }

    /// Called every frame: start recording once held past the threshold
    pub fn tick(&mut self, now: Instant, threshold: Duration) -> PttAction {
        match self.pressed_at {
            Some(t) if !self.holding && now.duration_since(t) >= threshold => {
                self.holding = true;
                PttAction::StartRecording
            }
            _ => PttAction::None,
        }
    }

    pub fn key_up(&mut self, now: Instant, threshold: Duration) -> PttAction {
        // Give tick one chance first: if the threshold was crossed and the key released between two frames, it still counts as push-to-talk
        let started = self.tick(now, threshold) == PttAction::StartRecording;
        let was_pressed = self.pressed_at.take().is_some();
        if self.holding {
            self.holding = false;
            // Crossed the threshold exactly at this moment: the recording span is zero, same as an accidental press, so treat it as a space
            return if started { PttAction::TypeSpace } else { PttAction::StopRecording };
        }
        if was_pressed { PttAction::TypeSpace } else { PttAction::None }
    }

    /// When the window loses focus etc.: abandon the current key press
    pub fn cancel(&mut self) -> PttAction {
        self.pressed_at = None;
        if std::mem::take(&mut self.holding) {
            PttAction::StopRecording
        } else {
            PttAction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_millis(250);

    #[test]
    fn quick_tap_types_space() {
        let mut p = PushToTalk::default();
        let t0 = Instant::now();
        p.key_down(t0);
        assert_eq!(p.tick(t0 + Duration::from_millis(100), T), PttAction::None);
        assert_eq!(p.key_up(t0 + Duration::from_millis(120), T), PttAction::TypeSpace);
    }

    #[test]
    fn hold_records_and_release_stops() {
        let mut p = PushToTalk::default();
        let t0 = Instant::now();
        p.key_down(t0);
        assert_eq!(p.tick(t0 + Duration::from_millis(300), T), PttAction::StartRecording);
        // Key repeats don't reset
        p.key_down(t0 + Duration::from_millis(350));
        assert_eq!(p.tick(t0 + Duration::from_millis(400), T), PttAction::None);
        assert_eq!(p.key_up(t0 + Duration::from_millis(2000), T), PttAction::StopRecording);
        assert!(!p.is_holding());
    }

    #[test]
    fn cancel_while_holding_stops() {
        let mut p = PushToTalk::default();
        let t0 = Instant::now();
        p.key_down(t0);
        p.tick(t0 + Duration::from_millis(300), T);
        assert_eq!(p.cancel(), PttAction::StopRecording);
        assert_eq!(p.key_up(t0 + Duration::from_millis(400), T), PttAction::None);
    }
}
