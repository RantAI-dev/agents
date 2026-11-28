//! Bounded agent step budget tracker.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepBudget {
    max_steps: u32,
    used: u32,
}

impl StepBudget {
    #[must_use]
    pub const fn new(max_steps: u32) -> Self {
        Self { max_steps, used: 0 }
    }

    #[must_use]
    pub const fn remaining(&self) -> u32 {
        self.max_steps.saturating_sub(self.used)
    }

    pub const fn consume_one(&mut self) -> bool {
        if self.used >= self.max_steps {
            return false;
        }
        self.used += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halts_precisely_at_max_steps() {
        let mut budget = StepBudget::new(2);
        assert!(budget.consume_one());
        assert!(budget.consume_one());
        assert!(!budget.consume_one());
        assert_eq!(budget.remaining(), 0);
    }
}
