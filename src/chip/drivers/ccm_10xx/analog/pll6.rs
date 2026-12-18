//! The ENET PLL.
//!
//! The PLL provides a clock source for one or two ENET MACs, along
//! with a 25MHz clock reference.
//!
//! # Example
//!
//! Establish a 50MHz reference clock for an RMII PHY connected to ENET1.
//!
//! ```no_run
//! use imxrt_hal as hal;
//! # use imxrt_ral as ral;
//!
//! use hal::ccm::analog::pll6;
//!
//! let mut ccm_analog = // imxrt-ral instance...
//! # unsafe { ral::ccm_analog::CCM_ANALOG::instance() };
//! pll6::restart(
//!     &mut ccm_analog,
//!     pll6::Outputs {
//!         enet1: Some(pll6::Frequency::MHz50),
//!         ..Default::default()
//!     },
//! );
//! ```

use crate::ral::{self, ccm_analog};

/// Frequency selection for an ENET clock.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Frequency {
    /// 25MHz.
    MHz25 = 0,
    /// 50MHz.
    MHz50 = 1,
    /// 100MHz.
    MHz100 = 2,
    /// 125MHz.
    MHz125 = 3,
}

impl Frequency {
    /// Returns the frequency, in Hz.
    pub const fn hz(self) -> u32 {
        match self {
            Self::MHz25 => 25_000_000,
            Self::MHz50 => 50_000_000,
            Self::MHz100 => 100_000_000,
            Self::MHz125 => 125_000_000,
        }
    }
}

/// PLL6 output clocks.
///
/// By default, all outputs are disabled.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outputs {
    /// The ENET1 reference clock, or `None` to disable.
    ///
    /// If your MCU only has one ENET MAC, then this is that
    /// MAC.
    pub enet1: Option<Frequency>,
    /// The ENET2 reference clock, or `None` to disable.
    ///
    /// Does nothing if your MCU only has one ENET peripheral.
    pub enet2: Option<Frequency>,
    /// `true` to enable the fixed 25MHz reference.
    pub enet_25m: bool,
}

/// Restart PLL6 with the configured outputs.
///
/// PLL6 should not be driving any components
/// when this restart happens. You're responsible
/// for switching over clocks. Note that the restart
/// affects all outputs, including those that aren't
/// changing.
///
/// When this function returns, PLL6 is running and
/// stable.
#[inline(always)]
pub fn restart(ccm_analog: &mut ccm_analog::CCM_ANALOG, outputs: Outputs) {
    ral::write_reg!(ral::ccm_analog, ccm_analog, PLL_ENET, BYPASS: 1, POWERDOWN: 1);
    // Clears POWERDOWN from above. Stay in bypass until the PLL is stable.
    ral::write_reg!(
        ral::ccm_analog,
        ccm_analog,
        PLL_ENET,
        BYPASS: 1,
        ENABLE: outputs.enet1.is_some() as u32,
        DIV_SELECT: outputs.enet1.map_or(0, |freq| freq as u32),
        ENET2_REF_EN: outputs.enet2.is_some() as u32,
        ENET2_DIV_SELECT: outputs.enet2.map_or(0, |freq| freq as u32),
        ENET_25M_REF_EN: outputs.enet_25m as u32
    );
    while ral::read_reg!(ral::ccm_analog, ccm_analog, PLL_ENET, LOCK == 0) {}
    ral::write_reg!(ral::ccm_analog, ccm_analog, PLL_ENET_CLR, BYPASS: 1);
}
