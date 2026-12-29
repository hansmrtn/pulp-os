pub struct SwitchDebouncer {
    stable: bool,
    candidate: bool,
    changed_at: u64,
}

impl SwitchDebouncer {
    pub fn new(on: bool) -> Self {
        Self {
            stable: on,
            candidate: on,
            changed_at: 0,
        }
    }

    pub fn update(&mut self, on: bool, now_ms: u64) -> bool {
        if on != self.candidate {
            self.candidate = on;
            self.changed_at = now_ms;
        }
        if now_ms.saturating_sub(self.changed_at) >= 30 {
            self.stable = self.candidate;
        }
        self.stable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_position_is_immediately_available() {
        assert!(SwitchDebouncer::new(true).update(true, 0));
        assert!(!SwitchDebouncer::new(false).update(false, 0));
    }

    #[test]
    fn bounce_does_not_switch_the_light() {
        let mut switch = SwitchDebouncer::new(false);
        assert!(!switch.update(true, 10));
        assert!(!switch.update(false, 20));
        assert!(!switch.update(true, 30));
        assert!(!switch.update(true, 59));
        assert!(switch.update(true, 60));
        assert!(switch.update(false, 70));
        assert!(switch.update(false, 99));
        assert!(!switch.update(false, 100));
    }
}
