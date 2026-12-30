//! How many pixels of the screen a cell takes. That changes with the zoom of the page and with the monitor
//! the window is on, and the pictures are painted again for it.

/// Quantized cell-metric and DPR snapshot used to skip steady-frame DOM work when
/// neither placements nor backing pixel density changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackingScale {
    cell_w_bits: u32,
    cell_h_bits: u32,
    dpr_bits: u64,
}

impl BackingScale {
    pub fn new(cell_w: f32, cell_h: f32, dpr: f64) -> Self {
        let cw = if cell_w.is_finite() && cell_w > 0.0 {
            cell_w
        } else {
            0.0
        };
        let ch = if cell_h.is_finite() && cell_h > 0.0 {
            cell_h
        } else {
            0.0
        };
        let dpr = if dpr.is_finite() && dpr > 0.0 {
            dpr
        } else {
            1.0
        };
        Self {
            cell_w_bits: cw.to_bits(),
            cell_h_bits: ch.to_bits(),
            dpr_bits: dpr.to_bits(),
        }
    }

    pub fn cell_w(self) -> f32 {
        f32::from_bits(self.cell_w_bits)
    }

    pub fn cell_h(self) -> f32 {
        f32::from_bits(self.cell_h_bits)
    }

    pub fn dpr(self) -> f64 {
        f64::from_bits(self.dpr_bits)
    }
}

/// Pure state for `listen::DprWatch`: tracks which `devicePixelRatio` the active one-shot
/// `matchMedia("(resolution: <dpr>dppx)")` listener is armed for and whether its `change`
/// event has already consumed it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DprWatchState {
    armed_dpr_bits: Option<u64>,
    consumed: bool,
}

impl DprWatchState {
    /// Marks the active one-shot listener as consumed when its `change` event fires.
    pub fn on_fired(&mut self) {
        self.consumed = true;
    }

    /// Clears the watched state (on shell stop or before removing the listener).
    pub fn clear(&mut self) {
        self.armed_dpr_bits = None;
        self.consumed = false;
    }

    /// Returns `true` if a fresh `matchMedia` listener must be armed for `dpr`: whenever
    /// none is armed, `dpr` changed, or the previous one-shot listener was consumed (even
    /// if DPR moved `A -> B -> A` before the handler ran).
    pub fn needs_arm(&self, dpr: f64) -> bool {
        let dpr = BackingScale::new(1.0, 1.0, dpr).dpr();
        self.consumed || self.armed_dpr_bits != Some(dpr.to_bits())
    }

    /// Records that a fresh one-shot listener is now armed for `dpr`.
    pub fn mark_armed(&mut self, dpr: f64) {
        let dpr = BackingScale::new(1.0, 1.0, dpr).dpr();
        self.armed_dpr_bits = Some(dpr.to_bits());
        self.consumed = false;
    }
}

#[cfg(test)]
mod tests;
