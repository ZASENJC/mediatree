use wasmtime::{Error, ResourceLimiter};

const MAX_TABLE_ELEMENTS: usize = 100_000;

/// The linear memory of one call, counted across every memory it owns.
/// `wasmtime::StoreLimits` applies its limit to each memory separately.
#[derive(Debug)]
pub struct Limits {
    memory_limit: usize,
    memory: usize,
    table_elements: usize,
    /// Set once a growth was refused, to tell a memory failure from an ordinary trap.
    pub refused: bool,
}

impl Limits {
    pub fn new(memory_limit: usize) -> Self {
        Self {
            memory_limit,
            memory: 0,
            table_elements: 0,
            refused: false,
        }
    }
}

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, Error> {
        let growth = desired.saturating_sub(current);
        let total = self.memory.saturating_add(growth);
        if total > self.memory_limit {
            self.refused = true;
            return Ok(false);
        }
        if maximum.is_some_and(|maximum| desired > maximum) {
            return Ok(false);
        }
        self.memory = total;
        Ok(true)
    }

    // `memory_grow_failed` is left alone: wasmtime also calls it for growths it never asked
    // about, so giving anything back there would let a guest erase its own total.

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        _: Option<usize>,
    ) -> Result<bool, Error> {
        let total = self
            .table_elements
            .saturating_add(desired.saturating_sub(current));
        if total > MAX_TABLE_ELEMENTS {
            return Ok(false);
        }
        self.table_elements = total;
        Ok(true)
    }

    // A component brings a few core instances and tables per exported interface.
    fn instances(&self) -> usize {
        64
    }

    fn tables(&self) -> usize {
        64
    }

    fn memories(&self) -> usize {
        8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1024 * 1024;

    #[test]
    fn growth_is_summed_across_memories() {
        let mut limits = Limits::new(64 * MIB);
        assert!(limits.memory_growing(0, 40 * MIB, None).unwrap());
        assert!(!limits.memory_growing(0, 40 * MIB, None).unwrap());
        assert!(limits.refused);
        assert!(limits.memory_growing(0, 24 * MIB, None).unwrap());
        assert!(!limits.memory_growing(24 * MIB, 24 * MIB + 1, None).unwrap());
    }

    #[test]
    fn a_refused_growth_is_not_counted_and_a_failed_one_gives_nothing_back() {
        let mut limits = Limits::new(64 * MIB);
        assert!(!limits.memory_growing(0, 2 * MIB, Some(MIB)).unwrap());
        assert!(!limits.refused);
        assert!(limits.memory_growing(0, 60 * MIB, None).unwrap());
        limits.memory_grow_failed(Error::msg("too large")).unwrap();
        assert!(!limits.memory_growing(0, 60 * MIB, None).unwrap());
    }
}
