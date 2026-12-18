use crate::{chip::ccm::clock_gate::*, ral};

/// Returns the ENET clock gate locators.
#[inline(always)]
pub const fn enet<const N: u8>() -> Locator
where
    ral::enet::Instance<N>: ral::Valid,
{
    [locator(CCGR1, CG5), locator(CCGR7, CG0)][if N == ral::SOLE_INSTANCE {
        N as usize
    } else {
        N as usize - 1
    }]
}
