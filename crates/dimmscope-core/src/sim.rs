//! Simulated memory with injectable faults.
//!
//! Used by the unit tests and by [`crate::selftest`] to prove that every
//! pattern detects the faults it claims to, on any machine.

use crate::algorithms::Memory;
use alloc::vec;
use alloc::vec::Vec;

/// Word-addressed simulated memory with configurable faults.
#[derive(Debug, Default, Clone)]
pub struct SimulatedMemory {
    /// Cell contents.
    pub cells: Vec<u64>,
    /// Stuck bits: `(index, bit, stuck value)`.
    pub stuck: Vec<(usize, u32, bool)>,
    /// Address-decoder fault: accesses to `.0` land on `.1`.
    pub alias: Option<(usize, usize)>,
    /// Coupling fault `(aggressor, victim, bit)`: any write that changes
    /// the aggressor inverts `bit` of the victim.
    pub coupling: Option<(usize, usize, u32)>,
    /// Weak cells `(index, bit)` that leak to 0 whenever memory is idle
    /// (retention / refresh fault).
    pub weak: Vec<(usize, u32)>,
    /// Intermittent fault `(index, bit, n)`: every `n`-th read of `index`
    /// returns `bit` flipped (marginal timing).
    pub intermittent: Option<(usize, u32, u32)>,
    reads: u32,
}

impl SimulatedMemory {
    /// Fault-free memory of `words` zeroed words.
    pub fn new(words: usize) -> Self {
        Self {
            cells: vec![0; words],
            ..Self::default()
        }
    }

    fn map(&self, i: usize) -> usize {
        match self.alias {
            Some((from, to)) if from == i => to,
            _ => i,
        }
    }

    fn apply_stuck(&self, i: usize, mut v: u64) -> u64 {
        for &(idx, bit, val) in &self.stuck {
            if idx == i {
                if val {
                    v |= 1 << bit;
                } else {
                    v &= !(1 << bit);
                }
            }
        }
        v
    }
}

impl Memory for SimulatedMemory {
    fn len(&self) -> usize {
        self.cells.len()
    }

    fn read(&mut self, i: usize) -> u64 {
        let j = self.map(i);
        let mut v = self.apply_stuck(j, self.cells[j]);
        if let Some((idx, bit, n)) = self.intermittent {
            if idx == j {
                self.reads = self.reads.wrapping_add(1);
                if n > 0 && self.reads.is_multiple_of(n) {
                    v ^= 1 << bit;
                }
            }
        }
        v
    }

    fn write(&mut self, i: usize, v: u64) {
        let j = self.map(i);
        let old = self.cells[j];
        self.cells[j] = self.apply_stuck(j, v);
        if let Some((agg, victim, bit)) = self.coupling {
            if agg == j && old != self.cells[j] && victim < self.cells.len() {
                self.cells[victim] ^= 1 << bit;
            }
        }
    }

    fn idle(&mut self, _ms: u64) {
        for &(idx, bit) in &self.weak {
            if let Some(c) = self.cells.get_mut(idx) {
                *c &= !(1 << bit);
            }
        }
    }
}
