//! Splits a mesh into the convex pieces it collides with: tunable.rs for
//! Tunable, halves.rs for a union's Default. The other files are their steps.

mod cells;
mod edges;
mod grid;
pub mod halves;
mod heap;
mod hull;
mod merge;
mod select;
mod solids;
#[cfg(test)]
mod tests;
pub mod tunable;
mod winding;

use std::sync::atomic::{AtomicU64, Ordering};

use glam::Vec3;

/// What splitting a mesh may cost. It is counted in steps of about a
/// nanosecond instead of timed, so a mesh is split or not split everywhere
/// alike.
pub struct Work<'a> {
    left: AtomicU64,
    stop: &'a (dyn Fn() -> bool + Sync),
}

/// Why a mesh has no pieces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsplit {
    Stopped,
    TooMuchWork,
    /// Nothing of it has an area, or its numbers can't be used.
    NoSurface,
}

impl<'a> Work<'a> {
    pub fn new(most: u64, stop: &'a (dyn Fn() -> bool + Sync)) -> Work<'a> {
        Work { left: AtomicU64::new(most), stop }
    }

    /// Call before the steps are taken, and from one thread.
    fn spend(&self, steps: usize) -> Result<(), Unsplit> {
        if (self.stop)() {
            return Err(Unsplit::Stopped);
        }
        let left = self.left.load(Ordering::Relaxed).checked_sub(steps as u64).ok_or(Unsplit::TooMuchWork)?;
        self.left.store(left, Ordering::Relaxed);
        Ok(())
    }

    /// The steps not taken.
    #[cfg(test)]
    pub fn left(&self) -> u64 {
        self.left.load(Ordering::Relaxed)
    }
}

struct Mesh {
    points: Vec<Vec3>,
    triangles: Vec<[u32; 3]>,
}
