//! Low-power serial peripheral interface.
//!
//! [`Lpspi`] implements select embedded HAL SPI traits for coordinating SPI I/O.
//! When using the trait implementations, make sure that [`set_bit_order`](Lpspi::set_bit_order)
//! is correct for your device. These settings apply when the driver internally defines the transaction.
//!
//! This driver also exposes the peripheral's lower-level, hardware-dependent transaction interface.
//! Create a [`Transaction`], then [`enqueue_transaction`](Lpspi::enqueue_transaction) before
//! sending data with [`enqueue_data`](Lpspi::enqueue_data). When using the transaction interface,
//! you're responsible for serializing your data into `u32` SPI words.
//!
//! # Chip selects (CS) in hardware or software
//!
//! Each iMXRT LPSPI instances have one or more hardware-controlled chip selects (CS). Using
//! the hardware-controlled CS means that you do not need a GPIO to coordinate SPI operations.
//! Blocking full-duplex transfers and writes will observe an asserted chip select while data
//! frames are exchanged / written.
//!
//! By default, this driver interface *does not* require a chip select pin, and you're expected
//! to manage chip select *in software*. However, if you separately mux a pin to act as a chip
//! select, the LPSPI manages it *in harware*.
//!
//! This behavior applies to both
//!
//! - the embedded-hal 0.2 blocking SPI trait implementations.
//! - the embedded-hal 1.0 `SpiBus` implementation.
//!
//! If you're relying on hardware-controlled chip selects, use [`set_pcs`](Lpspi::set_pcs) to
//! change the chip select used for subsequent transactions.
//!
//! # Peripheral support
//!
//! By default, the driver behaves as a SPI controller, coordinating I/O for other SPI peripherals.
//! To behave like a peripheral, use [`set_peripheral_enable`](Disabled::set_peripheral_enable).
//!
//! As of this writing, you're expected to use the lower-level interface to perform device I/O.
//!
//! # Example
//!
//! Initialize an LPSPI controller with a 1MHz SCK. To understand how to configure the LPSPI
//! peripheral clock, see the [`ccm::lpspi_clk`](crate::ccm::lpspi_clk) documentation.
//!
//! This example is expected to use a software-managed chip select, *not depicted*. To configure
//! a hardware-managed chip select, you may choose to mux another pin.
//!
//! ```no_run
//! use imxrt_hal as hal;
//! use imxrt_ral as ral;
//! # use eh1 as embedded_hal;
//! use embedded_hal::spi::SpiBus;
//! use hal::lpspi::{Lpspi, Pins, SamplePoint};
//! use ral::lpspi::LPSPI4;
//!
//! let mut pads = // Handle to all processor pads...
//!     # unsafe { imxrt_iomuxc::imxrt1060::Pads::new() };
//!
//! # || -> Option<()> {
//! let spi_pins = Pins {
//!     sdo: pads.gpio_b0.p02,
//!     sdi: pads.gpio_b0.p01,
//!     sck: pads.gpio_b0.p03,
//!     // Observe there's no required chip select.
//! };
//!
//! // To use a hardware-managed chip select, separately
//! // prepare that pin, as shown here. Otherwise, you
//! // will need to manage your chip select in software.
//! hal::iomuxc::lpspi::prepare(&mut pads.gpio_b0.p00);
//!
//! let spi4 = unsafe { LPSPI4::instance() };
//! let mut spi = Lpspi::with_pins(
//!     spi4,
//!     spi_pins,
//! );
//!
//! # const LPSPI_CLK_HZ: u32 = 1;
//! spi.disabled(|spi| {
//!     spi.set_clock_hz(LPSPI_CLK_HZ, 1_000_000);
//!     spi.set_sample_point(SamplePoint::Edge);
//! });
//!
//! let mut buffer: [u8; 3] = [1, 2, 3];
//! // TODO: assert your software-managed chip select.
//! spi.transfer_in_place(&mut buffer).ok()?;
//! // TODO: deassert your software-managed chip select.
//! # Some(()) }();
//! ```
//!
//! # Limitations
//!
//! Due to [a hardware defect][1], this driver does not yet support the EH02 SPI transaction API.
//! An early iteration of this driver reproduced the issue discussed in that forum. This driver may
//! be able to work around the defect in software, but it hasn't been explored.
//!
//! [1]: https://community.nxp.com/t5/i-MX-RT/RT1050-LPSPI-last-bit-not-completing-in-continuous-mode/m-p/898460
//!
//! [`Transaction`] exposes the continuous / continuing flags, so you're free to model advanced
//! transactions. However, keep in mind that disabling the receiver during a continuous transaction
//! may not work as expected.

use core::marker::PhantomData;
use core::task::Poll;

use crate::iomuxc::{consts, lpspi};
use crate::ral;

/// Any LPSPI instance.
type AnyInstance = crate::AnyInstance<ral::lpspi::RegisterBlock>;

pub use eh02::spi::{MODE_0, MODE_1, MODE_2, MODE_3, Mode, Phase, Polarity};

/// Data direction.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Transmit direction (leaving the peripheral).
    Tx,
    /// Receive direction (entering the peripheral).
    Rx,
}

/// Bit order.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum BitOrder {
    /// Data is transferred most significant bit first (default).
    #[default]
    Msb,
    /// Data is transferred least significant bit first.
    Lsb,
}

/// Receive sample point behavior.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplePoint {
    /// Input data is sampled on SCK edge.
    Edge,
    /// Input data is sampled on delayed SCK edge.
    DelayedEdge,
}

/// Possible errors when interfacing the LPSPI.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LpspiError {
    /// The transaction frame size is incorrect.
    ///
    /// The frame size, in bits, must be between 8 bits and
    /// 4095 bits.
    FrameSize,
    /// FIFO error in the given direction.
    Fifo(Direction),
}

/// Peripheral chip select.
///
/// Use this in [`Transaction`] to select the hardware-managed
/// chip select. Note that the hardware only uses the hardware-managed
/// chip select if the pin is muxed for its PCS alternate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum Pcs {
    /// Use PCS0 (default) for the next transaction.
    #[default]
    Pcs0,
    /// Use PCS1 for the next transaction.
    Pcs1,
    /// Use PCS2 for the next transaction.
    Pcs2,
    /// Use PCS3 for the next transaction.
    Pcs3,
}

/// The hardware chip select polarity.
///
/// Use [`Disabled::set_chip_select_polarity`] to configure
/// each chip select's polarity. Consult your peripheral's
/// documentation to understand which polarity is expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum PcsPolarity {
    /// The chip select is active low.
    ///
    /// When idle, the chip select is high. This is
    /// the default state.
    #[default]
    ActiveLow,
    /// The chip select is active high.
    ///
    /// When idle, the chip select is low.
    ActiveHigh,
}

/// An LPSPI transaction definition.
///
/// The transaction defines how many bits the driver sends or recieves.
/// It also describes
///
/// - endianness
/// - bit order
/// - transmit and receive masking
/// - continuous and continuing transfers (default: both disabled)
/// - the hardware-managed peripheral chip select, [`Pcs`]
///
/// The LPSPI enqueues the transaction data into the transmit
/// FIFO. When it pops the values from the FIFO, the values take
/// effect immediately. This may affect, or abort, any ongoing
/// transactions. Consult the reference manual to understand when
/// you should enqueue transaction definitions, since it may only
/// be supported on word / frame boundaries.
///
/// Construct `Transaction` with [`new`](Self::new), and supply
/// the number of **bits** to transmit per frame.
///
/// ```
/// use imxrt_hal as hal;
/// use hal::lpspi::Transaction;
///
/// // Send one u32.
/// let mut transaction
///     = Transaction::new(8 * core::mem::size_of::<u32>() as u16).unwrap();
///
/// // Transactions can be computed at compile time.
/// const TRANS: Transaction = {
///     let Ok(mut t) = Transaction::new(16) else { panic!(); };
///     t.set_receive_data_mask(true);
///     t.set_mode(hal::lpspi::MODE_2);
///     t
/// };
/// ```
///
/// Once constructed, use the `set_*` methods to change the
/// configuration.
///
/// # Continuous transactions
///
/// The pseudo-code below shows how to set [`continuous`](Self::set_continuous) and
/// [`continuing`](Self::set_continuing) to model a continuous transaction. Keep in
/// mind the hardware limitations; see the [module-level docs](crate::lpspi#limitations) for
/// details.
///
/// ```
/// use imxrt_hal as hal;
/// use hal::lpspi::Transaction;
///
/// // Skipping LPSPI initialization; see module-level example.
///
/// // Start byte exchange as a continuous transaction. Each frame
/// // exchanges one byte (eight bits) with a device.
/// # || -> Result<(), hal::lpspi::LpspiError> {
/// let mut transaction = Transaction::new(8)?;
/// transaction.set_continuous(true);
/// // Enqueue transaction with LPSPI...
/// // Enqueue one byte with LPSPI...   <-- PCS asserts here.
///
/// # let buffer: [u8; 5] = [0; 5];
/// for byte in buffer {
///     // Set 'continuing' to indicate that the next
///     // transaction continues the previous one...
///     transaction.set_continuing(true);
///
///     // Enqueue transaction with LPSPI...
///     // Enqueue byte with LPSPI...
/// }
///
/// transaction.set_continuous(false);
/// transaction.set_continuing(false);
/// // Enqueue transaction with LPSPI... <-- PCS de-asserts here.
/// # Ok(()) }().unwrap();
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Transaction(u32);

impl Transaction {
    /// Enable byte swap.
    ///
    /// When enabled (`true`), swap bytes within the `u32` word. This allows
    /// you to change the endianness of the 32-bit word transfer. The
    /// default is `false`.
    #[inline(always)]
    pub const fn set_byte_swap(&mut self, swap: bool) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::BYSW::mask;
        self.0 |= (swap as u32) << ral::lpspi::TCR::BYSW::offset;
        self
    }

    /// Bit order.
    ///
    /// See [`BitOrder`] for details. The default is [`BitOrder::Msb`].
    #[inline(always)]
    pub const fn set_bit_order(&mut self, bit_order: BitOrder) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::LSBF::mask;
        self.0 |= (bit_order as u32) << ral::lpspi::TCR::LSBF::offset;
        self
    }

    /// Mask the received data.
    ///
    /// If `true`, the peripheral discards received data. Use this
    /// when you only care about sending data. The default is `false`;
    /// the peripheral puts received data in the receive FIFO.
    #[inline(always)]
    pub const fn set_receive_data_mask(&mut self, rxmask: bool) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::RXMSK::mask;
        self.0 |= (rxmask as u32) << ral::lpspi::TCR::RXMSK::offset;
        self
    }

    /// Mask the transmit data.
    ///
    /// If `true`, the peripheral doesn't send any data. Use this when
    /// you only care about receiving data. The default is `false`;
    /// the peripheral expects to send data using the transmit FIFO.
    #[inline(always)]
    pub const fn set_transmit_data_mask(&mut self, txmask: bool) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::TXMSK::mask;
        self.0 |= (txmask as u32) << ral::lpspi::TCR::TXMSK::offset;
        self
    }

    /// Indicates (`true`) the start of a continuous transfer.
    ///
    /// If set, the peripherals chip select will remain asserted after
    /// exchanging the frame. This allows you to enqueue new commands
    /// and data words within the same transaction. Those new commands
    /// should have [`continuing`](Self::set_continuing) set to `true`.
    ///
    /// The default is `false`; chip select de-asserts after exchanging
    /// the frame. To stop a continuous transfer, enqueue a new `Transaction`
    /// in which this flag, and `continuing`, is false.
    #[inline(always)]
    pub const fn set_continuous(&mut self, cont: bool) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::CONT::mask;
        self.0 |= (cont as u32) << ral::lpspi::TCR::CONT::offset;
        self
    }

    /// Indicates (`true`) that this command belongs to a previous transaction.
    ///
    /// Set this to indicate that this new `Transaction` belongs to a previous
    /// `Transaction`, one that had [`continuous`](Self::set_continuous) set.
    /// The default value is `false`.
    #[inline(always)]
    pub const fn set_continuing(&mut self, contc: bool) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::CONTC::mask;
        self.0 |= (contc as u32) << ral::lpspi::TCR::CONTC::offset;
        self
    }

    /// The SPI mode for the transaction.
    ///
    /// By default, this is [`MODE_0`].
    #[inline(always)]
    pub const fn set_mode(&mut self, mode: Mode) -> &mut Self {
        self.0 &= !(ral::lpspi::TCR::CPOL::mask | ral::lpspi::TCR::CPHA::mask);

        let cpol = if matches!(mode.polarity, Polarity::IdleHigh) {
            ral::lpspi::TCR::CPOL::RW::CPOL_1
        } else {
            ral::lpspi::TCR::CPOL::RW::CPOL_0
        };

        let cpha = if matches!(mode.phase, Phase::CaptureOnSecondTransition) {
            ral::lpspi::TCR::CPHA::RW::CPHA_1
        } else {
            ral::lpspi::TCR::CPHA::RW::CPHA_0
        };

        self.0 |= (cpol << ral::lpspi::TCR::CPOL::offset) | (cpha << ral::lpspi::TCR::CPHA::offset);

        self
    }

    /// Selects the hardware-managed peripheral chip select for the transaction.
    ///
    /// See [`Pcs`] for more information.
    #[inline(always)]
    pub const fn set_pcs(&mut self, pcs: Pcs) -> &mut Self {
        self.0 &= !ral::lpspi::TCR::PCS::mask;
        self.0 |= (pcs as u32) << ral::lpspi::TCR::PCS::offset;
        self
    }
}

impl Transaction {
    /// Defines a transaction for a `u32` buffer.
    ///
    /// After successfully defining a transaction of this buffer,
    /// supply it to the LPSPI driver, then start sending the
    /// data.
    ///
    /// Returns an error if any are true:
    ///
    /// - the buffer is empty.
    /// - there's more than 128 elements in the buffer.
    pub fn new_u32s(data: &[u32]) -> Result<Self, LpspiError> {
        Transaction::new_words(data)
    }

    fn new_words<W>(data: &[W]) -> Result<Self, LpspiError> {
        if let Ok(frame_size) = u16::try_from(8 * core::mem::size_of_val(data)) {
            Transaction::new(frame_size)
        } else {
            Err(LpspiError::FrameSize)
        }
    }

    const fn frame_size_valid(frame_size: u16) -> bool {
        const MIN_FRAME_SIZE: u16 = 8;
        const MAX_FRAME_SIZE: u16 = 1 << 12;
        const WORD_SIZE: u16 = 32;

        let last_frame_size = frame_size % WORD_SIZE;

        MIN_FRAME_SIZE <= frame_size && frame_size <= MAX_FRAME_SIZE && (1 != last_frame_size)
    }

    /// Define a transaction by specifying the frame size, in bits.
    ///
    /// The frame size describes the number of bits that will be transferred and
    /// received during the next transaction. Specifically, it describes the number
    /// of bits for which the PCS pin signals a transaction.
    ///
    /// # Requirements
    ///
    /// - `frame_size` fits within 12 bits; the implementation enforces this maximum value.
    /// - The minimum value for `frame_size` is 8; the implementation enforces this minimum
    ///   value.
    /// - The last 32-bit word in the frame is at least 2 bits long.
    pub const fn new(frame_size: u16) -> Result<Self, LpspiError> {
        if Self::frame_size_valid(frame_size) {
            Ok(Self(frame_size as u32 - 1))
        } else {
            Err(LpspiError::FrameSize)
        }
    }
}

/// Sets the clock speed parameters.
///
/// This should only happen when the LPSPI peripheral is disabled.
fn compute_spi_clock(source_clock_hz: u32, spi_clock_hz: u32) -> ClockConfigs {
    // Round up, so we always get a resulting SPI clock that is
    // equal or less than the requested frequency.
    let half_div =
        u32::try_from(1 + u64::from(source_clock_hz - 1) / (u64::from(spi_clock_hz) * 2)).unwrap();

    // Make sure SCKDIV is between 0 and 255
    // For some reason SCK starts to misbehave in between frames
    // if half_div is less than 3.
    let half_div = half_div.clamp(3, 128);
    // Because half_div is in range [3,128], sckdiv is in range [4, 254].
    let sckdiv = 2 * (half_div - 1);

    ClockConfigs {
        // Delay between two clock transitions of two consecutive transfers
        // is exactly sckdiv/2, which causes the transfer to be seamless.
        dbt: (half_div - 1) as u8,
        // Add one sckdiv/2 setup and hold time before and after the transfer,
        // to make sure the signal is stable at sample time
        pcssck: (half_div - 1) as u8,
        sckpcs: (half_div - 1) as u8,
        sckdiv: sckdiv as u8,
    }
}

/// LPSPI clock configurations.
///
/// This is a low-level API. You should prefer [`set_clock_hz`](Disabled::set_clock_hz)
/// if you're not sure how to use these configurations.
///
/// All delays and dividers are in terms of the LPSPI functional clock cycles. They're
/// written directly to the corresponding clock configuration register fields. See inline
/// documentation to understand what values of zero represent.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClockConfigs {
    /// SCK-to-PCS delay.
    ///
    /// This value is off-by-one: a value of zero indicates one cycle.
    pub sckpcs: u8,
    /// PCS-to-SCK delay.
    ///
    /// This value is off-by-one: a value of zero indicates one cycle.
    pub pcssck: u8,
    /// Delay between transfers.
    ///
    /// For normal transactions, this affects the PCS negation duration. In this
    /// configuration, this value is off-by-two: a value of zero indicates two cycle.
    ///
    /// For continuous transactions, this affects the clock delay between words.
    /// In this configuration, this value is off-by-one.
    pub dbt: u8,
    /// SCK divider.
    ///
    /// This value is off-by-two: a value of zero indicates two cycles.
    pub sckdiv: u8,
}

impl ClockConfigs {
    const fn as_raw(self) -> u32 {
        use ral::lpspi::CCR;
        ((self.sckpcs as u32) << CCR::SCKPCS::offset)
            | ((self.pcssck as u32) << CCR::PCSSCK::offset)
            | ((self.dbt as u32) << CCR::DBT::offset)
            | ((self.sckdiv as u32) << CCR::SCKDIV::offset)
    }
}

/// In-memory clock configuration register values.
///
/// Newer LPSPI IP blocks, like those found on the 1180, have `CCR[DBT]`
/// and `CCR[SCKDIV]` fields that are WO/RAZ. RAZ is incompatible
/// with older IP blocks, like those found on all the other MCUs.
///
/// If we cache these values, all RMW on CCR will behave as if we
/// read those values through the register.
struct CcrCache {
    dbt: u8,
    sckdiv: u8,
}

impl CcrCache {
    /// Reac the clock configuration values, considering the cached values.
    fn read_ccr(&self, lpspi: &ral::lpspi::RegisterBlock) -> ClockConfigs {
        let (sckpcs, pcssck) = ral::read_reg!(ral::lpspi, lpspi, CCR, SCKPCS, PCSSCK);
        ClockConfigs {
            sckpcs: sckpcs as u8,
            pcssck: pcssck as u8,
            dbt: self.dbt,
            sckdiv: self.sckdiv,
        }
    }
    /// Update the cached values.
    fn update(&mut self, clock_configs: ClockConfigs) {
        self.dbt = clock_configs.dbt;
        self.sckdiv = clock_configs.sckdiv;
    }
}

/// An LPSPI driver.
///
/// The driver exposes low-level methods for coordinating
/// DMA transfers. However, you may find it easier to use the
/// [`dma`](crate::dma) interface to coordinate DMA transfers.
///
/// The driver implements `embedded-hal` SPI traits. You should prefer
/// these implementations for their ease of use.
///
/// See the [module-level documentation](crate::lpspi) for an example
/// of how to construct this driver.
pub struct Lpspi {
    pub(crate) lpspi: AnyInstance,
    bit_order: BitOrder,
    mode: Mode,
    ccr_cache: CcrCache,
    pcs: Pcs,
}

/// Pins for a LPSPI device.
///
/// Consider using type aliases to simplify your usage:
///
/// ```no_run
/// use imxrt_hal as hal;
/// use imxrt_iomuxc::imxrt1060::gpio_b0::*;
///
/// // SPI pins used in my application
/// type LpspiPins = hal::lpspi::Pins<
///     GPIO_B0_02,
///     GPIO_B0_01,
///     GPIO_B0_03,
/// >;
/// ```
pub struct Pins<SDO, SDI, SCK> {
    /// Serial data out
    ///
    /// Data travels from the SPI host controller to the SPI device.
    pub sdo: SDO,
    /// Serial data in
    ///
    /// Data travels from the SPI device to the SPI host controller.
    pub sdi: SDI,
    /// Serial clock
    pub sck: SCK,
}

impl Lpspi {
    /// Create a new LPSPI driver from the RAL LPSPI instance and a set of pins.
    ///
    /// When this call returns, the LPSPI pins are configured for their function.
    /// The peripheral is enabled after reset. The LPSPI clock speed is unspecified.
    /// The mode is [`MODE_0`]. The sample point is [`SamplePoint::DelayedEdge`].
    ///
    /// The pins are consumed to ensure they're properly configured, but they
    /// are not stored in the driver.
    pub fn with_pins<SDO, SDI, SCK, const N: u8>(
        lpspi: ral::lpspi::Instance<N>,
        mut pins: Pins<SDO, SDI, SCK>,
    ) -> Self
    where
        SDO: lpspi::Pin<Module = consts::Const<N>, Signal = lpspi::Sdo>,
        SDI: lpspi::Pin<Module = consts::Const<N>, Signal = lpspi::Sdi>,
        SCK: lpspi::Pin<Module = consts::Const<N>, Signal = lpspi::Sck>,
    {
        lpspi::prepare(&mut pins.sdo);
        lpspi::prepare(&mut pins.sdi);
        lpspi::prepare(&mut pins.sck);
        Self::init(lpspi)
    }

    /// Create a new LPSPI driver from the RAL LPSPI instance.
    ///
    /// This is similar to [`with_pins()`](Self::with_pins), but it does not configure
    /// pins. You're responsible for configuring pins, and for making sure
    /// the pin configuration doesn't change while this driver is in use.
    pub fn without_pins<const N: u8>(lpspi: ral::lpspi::Instance<N>) -> Self {
        Self::init(lpspi)
    }

    fn init<const N: u8>(lpspi: ral::lpspi::Instance<N>) -> Self {
        let lpspi: AnyInstance = crate::into_any(lpspi);
        let spi = Lpspi {
            lpspi,
            bit_order: BitOrder::default(),
            mode: MODE_0,
            // Once we issue a reset, below, these are zero.
            ccr_cache: CcrCache { dbt: 0, sckdiv: 0 },
            pcs: Pcs::default(),
        };

        // Reset and disable
        ral::modify_reg!(ral::lpspi, spi.lpspi, CR, MEN: MEN_0, RST: RST_1);
        while spi.is_enabled() {}
        ral::modify_reg!(ral::lpspi, spi.lpspi, CR, RST: RST_0);

        // Reset Fifos
        ral::modify_reg!(ral::lpspi, spi.lpspi, CR, RTF: RTF_1, RRF: RRF_1);

        // Configure master mode
        ral::write_reg!(
            ral::lpspi,
            spi.lpspi,
            CFGR1,
            MASTER: MASTER_1,
            SAMPLE: SAMPLE_1
        );

        let tx_fifo_size = spi.max_watermark(Direction::Tx);
        // Configure watermarks
        ral::write_reg!(ral::lpspi, spi.lpspi, FCR,
            RXWATER: 0,               // Notify when we have any data available
            TXWATER: u32::from(tx_fifo_size) / 2 // Nofify when we have at least tx_fifo_size/2 space available
        );

        ral::write_reg!(ral::lpspi, spi.lpspi, CR, MEN: MEN_1);

        spi
    }

    /// Indicates if the driver is (`true`) or is not (`false`) enabled.
    pub fn is_enabled(&self) -> bool {
        ral::read_reg!(ral::lpspi, self.lpspi, CR, MEN == MEN_1)
    }

    /// Enable (`true`) or disable (`false`) the peripheral.
    ///
    /// Note that disabling does not take effect immediately; instead the
    /// peripheral finishes the current transfer and then disables itself.
    /// It is required to check [`is_enabled()`](Self::is_enabled) repeatedly until the
    /// peripheral is actually disabled.
    pub fn set_enable(&mut self, enable: bool) {
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, MEN: enable as u32)
    }

    /// Reset the driver.
    ///
    /// Note that this may not not reset all peripheral state, like the
    /// enabled state.
    pub fn reset(&mut self) {
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, RST: RST_1);
        while ral::read_reg!(ral::lpspi, self.lpspi, CR, RST == RST_1) {
            ral::modify_reg!(ral::lpspi, self.lpspi, CR, RST: RST_0);
        }
    }

    /// Returns the bit order configuration.
    ///
    /// See notes in [`set_bit_order`](Lpspi::set_bit_order) to
    /// understand when this configuration takes effect.
    pub fn bit_order(&self) -> BitOrder {
        self.bit_order
    }

    /// Set the bit order configuration.
    ///
    /// This applies to all higher-level write and transfer operations.
    /// If you're using the [`Transaction`] API with manual word reads
    /// and writes, set the configuration as part of the transaction.
    pub fn set_bit_order(&mut self, bit_order: BitOrder) {
        self.bit_order = bit_order;
    }

    /// Temporarily disable the LPSPI peripheral.
    ///
    /// The handle to a [`Disabled`](crate::lpspi::Disabled) driver lets you modify
    /// LPSPI settings that require a fully disabled peripheral.
    pub fn disabled<R>(&mut self, func: impl FnOnce(&mut Disabled) -> R) -> R {
        let mut disabled = Disabled::new(&mut self.lpspi, &mut self.ccr_cache);
        func(&mut disabled)
    }

    /// Read the status register.
    pub fn status(&self) -> Status {
        Status::from_bits_truncate(ral::read_reg!(ral::lpspi, self.lpspi, SR))
    }

    /// Clear the status flags.
    ///
    /// To clear status flags, set them high, then call `clear_status()`.
    ///
    /// The implementation will ensure that only the W1C bits are written, so it's
    /// OK to supply `Status::all()` to clear all bits.
    pub fn clear_status(&self, flags: Status) {
        let flags = flags & Status::W1C;
        ral::write_reg!(ral::lpspi, self.lpspi, SR, flags.bits());
    }

    /// Read the interrupt enable bits.
    pub fn interrupts(&self) -> Interrupts {
        Interrupts::from_bits_truncate(ral::read_reg!(ral::lpspi, self.lpspi, IER))
    }

    /// Set the interrupt enable bits.
    ///
    /// This writes the bits described by `interrupts` as is to the register.
    /// To modify the existing interrupts flags, you should first call [`interrupts`](Lpspi::interrupts)
    /// to get the current state, then modify that state.
    pub fn set_interrupts(&self, interrupts: Interrupts) {
        ral::write_reg!(ral::lpspi, self.lpspi, IER, interrupts.bits());
    }

    /// Clear any existing data in the SPI receive or transfer FIFOs.
    #[inline]
    pub fn clear_fifo(&mut self, direction: Direction) {
        match direction {
            Direction::Tx => ral::modify_reg!(ral::lpspi, self.lpspi, CR, RTF: RTF_1),
            Direction::Rx => ral::modify_reg!(ral::lpspi, self.lpspi, CR, RRF: RRF_1),
        }
    }

    /// Clear both FIFOs.
    pub fn clear_fifos(&mut self) {
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, RTF: RTF_1, RRF: RRF_1);
    }

    /// Returns the watermark level for the given direction.
    #[inline]
    pub fn watermark(&self, direction: Direction) -> u8 {
        (match direction {
            Direction::Rx => ral::read_reg!(ral::lpspi, self.lpspi, FCR, RXWATER),
            Direction::Tx => ral::read_reg!(ral::lpspi, self.lpspi, FCR, TXWATER),
        }) as u8
    }

    /// Returns the FIFO status.
    #[inline]
    pub fn fifo_status(&self) -> FifoStatus {
        let (rxcap, txcap) = ral::read_reg!(ral::lpspi, self.lpspi, PARAM, RXFIFO, TXFIFO);
        let (rxcount, txcount) = ral::read_reg!(ral::lpspi, self.lpspi, FSR, RXCOUNT, TXCOUNT);
        FifoStatus {
            rxcount: rxcount as u16,
            txcount: txcount as u16,
            rxcap: rxcap as u16,
            txcap: txcap as u16,
        }
    }

    /// Simply read whatever is in the receiver data register.
    fn read_data_unchecked(&self) -> u32 {
        ral::read_reg!(ral::lpspi, self.lpspi, RDR)
    }

    /// Read the data register.
    ///
    /// Returns `None` if the receive FIFO is empty. Otherwise, returns the complete
    /// read of the register. You're reponsible for interpreting the raw value as
    /// a data word, depending on the frame size.
    pub fn read_data(&mut self) -> Option<u32> {
        if ral::read_reg!(ral::lpspi, self.lpspi, RSR, RXEMPTY == RXEMPTY_0) {
            Some(self.read_data_unchecked())
        } else {
            None
        }
    }

    /// Place `word` into the transmit FIFO.
    ///
    /// This will result in the value being sent from the LPSPI.
    /// You're responsible for making sure that the transmit FIFO can
    /// fit this word.
    pub fn enqueue_data(&self, word: u32) {
        ral::write_reg!(ral::lpspi, self.lpspi, TDR, word);
    }

    /// Wait for transmit FIFO space in a (concurrent) spin loop.
    ///
    /// This future does not care about the TX FIFO watermark. Instead, it
    /// checks the FIFO's size with an additional read.
    pub(crate) async fn spin_for_fifo_space(&self) -> Result<(), LpspiError> {
        core::future::poll_fn(|_| {
            let status = self.status();
            if status.intersects(Status::TRANSMIT_ERROR) {
                return Poll::Ready(Err(LpspiError::Fifo(Direction::Tx)));
            }
            let fifo_status = self.fifo_status();
            if !fifo_status.is_full(Direction::Tx) {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            }
        })
        .await
    }

    pub(crate) fn wait_for_transmit_fifo_space(&self) -> Result<(), LpspiError> {
        crate::spin_on(self.spin_for_fifo_space())
    }

    /// Wait for receive data in a (concurrent) spin loop.
    ///
    /// This future does not care about the RX FIFO watermark. Instead, it
    /// checks the FIFO's size with an additional read.
    async fn spin_for_word(&self) -> Result<u32, LpspiError> {
        core::future::poll_fn(|_| {
            let status = self.status();
            if status.intersects(Status::RECEIVE_ERROR) {
                return Poll::Ready(Err(LpspiError::Fifo(Direction::Rx)));
            }

            let fifo_status = self.fifo_status();
            if !fifo_status.is_empty(Direction::Rx) {
                let data = self.read_data_unchecked();
                Poll::Ready(Ok(data))
            } else {
                Poll::Pending
            }
        })
        .await
    }

    /// Send `len` LPSPI words (u32s) out of the peripheral.
    ///
    /// Expected to run in a (concurrent) spin loop, possibly with
    /// `spin_receive`.
    async fn spin_transmit(
        &self,
        mut data: impl TransmitData,
        len: usize,
    ) -> Result<(), LpspiError> {
        for _ in 0..len {
            self.spin_for_fifo_space().await?;
            let word = data.next_word(self.bit_order);
            self.enqueue_data(word);
        }
        Ok(())
    }

    /// Accept `len` LPSPI words (u32s) from the peripheral.
    ///
    /// Expected to run in a (concurrent) spin loop, possibly with
    /// `spin_transmit`.
    async fn spin_receive(&self, mut data: impl ReceiveData, len: usize) -> Result<(), LpspiError> {
        for _ in 0..len {
            let word = self.spin_for_word().await?;
            data.next_word(self.bit_order, word);
        }
        Ok(())
    }

    /// Set the SPI mode for the peripheral.
    ///
    /// This only affects the next transfer; ongoing transfers
    /// will not be influenced.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// Return the peripheral chip select used in I/O.
    pub fn pcs(&self) -> Pcs {
        self.pcs
    }

    /// Set the peripheral chip select used in subsequent I/O.
    pub fn set_pcs(&mut self, pcs: Pcs) {
        self.pcs = pcs;
    }

    /// Place a transaction definition into the transmit FIFO.
    ///
    /// Once this definition is popped from the transmit FIFO, this may
    /// affect, or abort, any ongoing transactions.
    ///
    /// You're responsible for making sure there's space in the transmit
    /// FIFO for this transaction command; consider [`fifo_status`](Self::fifo_status).
    ///
    /// All `transaction` state takes priority over any software-managed
    /// driver state. For example, if your `transaction` uses PCS3, that's
    /// the PCS used in the next transaction, not whatever is returned by
    /// [`pcs`](Self::pcs).
    #[inline]
    pub fn enqueue_transaction(&self, transaction: Transaction) {
        ral::write_reg!(ral::lpspi, self.lpspi, TCR, transaction.0);
    }

    /// Wait for all ongoing transactions to be finished.
    pub fn flush(&mut self) -> Result<(), LpspiError> {
        loop {
            let status = self.status();

            if status.intersects(Status::RECEIVE_ERROR) {
                return Err(LpspiError::Fifo(Direction::Rx));
            }
            if status.intersects(Status::TRANSMIT_ERROR) {
                return Err(LpspiError::Fifo(Direction::Tx));
            }

            // Contributor testing reveals that the busy flag may not set once
            // the TX FIFO is filled. This means a sequence like
            //
            //     lpspi.write(&[...])?;
            //     lpspi.flush()?;
            //
            // could pass through flush without observing busy. Therefore, we
            // also check the FIFO contents. Even if the peripheral isn't
            // busy, the FIFO should be non-empty.
            //
            // We can't just rely on the FIFO contents, since the FIFO could be
            // empty while the transaction is completing. (There's data in the
            // shift register, and PCS is still asserted.)
            if !status.intersects(Status::BUSY) && self.fifo_status().is_empty(Direction::Tx) {
                return Ok(());
            }
        }
    }

    fn exchange_separate<W: Word>(
        &mut self,
        read: &mut [W],
        write: &[W],
    ) -> Result<(), LpspiError> {
        let larger_buffer: &[W] = if read.len() > write.len() {
            read
        } else {
            write
        };

        if larger_buffer.is_empty() {
            return Ok(());
        }

        let transaction = self.bus_transaction(larger_buffer)?;

        self.wait_for_transmit_fifo_space()?;
        self.enqueue_transaction(transaction);

        let tx_words = word_count(write);
        let rx_words = word_count(read);
        let total_words = tx_words.max(rx_words);

        let read_len = read.len();
        let write_len = write.len();
        let total_len = read_len.max(write_len);

        let dummies = total_len.saturating_sub(write_len);
        let discards = total_len.saturating_sub(read_len);

        let tx = self.spin_transmit(TransmitBuffer::with_dummies(write, dummies), total_words);
        let rx = self.spin_receive(ReceiveBuffer::with_discards(read, discards), total_words);

        crate::spin_on(futures::future::try_join(tx, rx))
            .inspect_err(|_| self.recover_from_error())?;

        Ok(())
    }

    fn exchange<W: Word>(&mut self, data: &mut [W]) -> Result<(), LpspiError> {
        if data.is_empty() {
            return Ok(());
        }

        let transaction = self.bus_transaction(data)?;

        self.wait_for_transmit_fifo_space()?;
        self.enqueue_transaction(transaction);

        let word_count = word_count(data);
        let (tx, rx) = transfer_in_place(data);

        crate::spin_on(futures::future::try_join(
            self.spin_transmit(tx, word_count),
            self.spin_receive(rx, word_count),
        ))
        .inspect_err(|_| self.recover_from_error())?;

        Ok(())
    }

    fn write_no_read<W: Word>(&mut self, data: &[W]) -> Result<(), LpspiError> {
        if data.is_empty() {
            return Ok(());
        }

        let mut transaction = self.bus_transaction(data)?;
        transaction.set_receive_data_mask(true);

        self.wait_for_transmit_fifo_space()?;
        self.enqueue_transaction(transaction);

        let word_count = word_count(data);
        let tx = TransmitBuffer::new(data);

        crate::spin_on(self.spin_transmit(tx, word_count)).inspect_err(|_| {
            self.recover_from_error();
        })?;

        Ok(())
    }

    fn read_no_write<W: Word>(&mut self, data: &mut [W]) -> Result<(), LpspiError> {
        if data.is_empty() {
            return Ok(());
        }

        let mut transaction = self.bus_transaction(data)?;
        transaction.set_transmit_data_mask(true);

        self.wait_for_transmit_fifo_space()?;
        self.enqueue_transaction(transaction);

        let word_count = word_count(data);
        let rx = ReceiveBuffer::new(data);

        crate::spin_on(self.spin_receive(rx, word_count)).inspect_err(|_| {
            self.recover_from_error();
        })?;

        Ok(())
    }

    /// Let the peripheral act as a DMA source.
    ///
    /// After this call, the peripheral will signal to the DMA engine whenever
    /// it has data available to read.
    pub fn enable_dma_receive(&mut self) {
        ral::modify_reg!(ral::lpspi, self.lpspi, FCR, RXWATER: 0); // No watermarks; affects DMA signaling
        ral::modify_reg!(ral::lpspi, self.lpspi, DER, RDDE: 1);
    }

    /// Stop the peripheral from acting as a DMA source.
    ///
    /// See the DMA chapter in the reference manual to understand when this
    /// should be called in the DMA transfer lifecycle.
    pub fn disable_dma_receive(&mut self) {
        while ral::read_reg!(ral::lpspi, self.lpspi, DER, RDDE == 1) {
            ral::modify_reg!(ral::lpspi, self.lpspi, DER, RDDE: 0);
        }
    }

    /// Let the peripheral act as a DMA destination.
    ///
    /// After this call, the peripheral will signal to the DMA engine whenever
    /// it has free space in its transfer buffer.
    pub fn enable_dma_transmit(&mut self) {
        ral::modify_reg!(ral::lpspi, self.lpspi, FCR, TXWATER: 0); // No watermarks; affects DMA signaling
        ral::modify_reg!(ral::lpspi, self.lpspi, DER, TDDE: 1);
    }

    /// Stop the peripheral from acting as a DMA destination.
    ///
    /// See the DMA chapter in the reference manual to understand when this
    /// should be called in the DMA transfer lifecycle.
    pub fn disable_dma_transmit(&mut self) {
        while ral::read_reg!(ral::lpspi, self.lpspi, DER, TDDE == 1) {
            ral::modify_reg!(ral::lpspi, self.lpspi, DER, TDDE: 0);
        }
    }

    /// Produces a pointer to the receiver data register.
    ///
    /// You should use this pointer when coordinating a DMA transfer.
    /// You're not expected to read from this pointer in software.
    pub fn rdr(&self) -> *const ral::RORegister<u32> {
        core::ptr::addr_of!(self.lpspi.RDR)
    }

    /// Produces a pointer to the transfer data register.
    ///
    /// You should use this pointer when coordinating a DMA transfer.
    /// You're not expected to read from this pointer in software.
    pub fn tdr(&self) -> *const ral::WORegister<u32> {
        core::ptr::addr_of!(self.lpspi.TDR)
    }

    fn max_watermark(&self, direction: Direction) -> u8 {
        (match direction {
            Direction::Rx => 1 << ral::read_reg!(ral::lpspi, self.lpspi, PARAM, RXFIFO),
            Direction::Tx => 1 << ral::read_reg!(ral::lpspi, self.lpspi, PARAM, TXFIFO),
        }) as u8
    }

    /// Reset all internal logic while preserving the driver's configurations.
    ///
    /// Unlike [`reset()`](Self::reset), this preserves all peripheral registers.
    pub fn soft_reset(&mut self) {
        // Backup previous registers
        let ier = ral::read_reg!(ral::lpspi, self.lpspi, IER);
        let der = ral::read_reg!(ral::lpspi, self.lpspi, DER);
        let cfgr0 = ral::read_reg!(ral::lpspi, self.lpspi, CFGR0);
        let cfgr1 = ral::read_reg!(ral::lpspi, self.lpspi, CFGR1);
        let dmr0 = ral::read_reg!(ral::lpspi, self.lpspi, DMR0);
        let dmr1 = ral::read_reg!(ral::lpspi, self.lpspi, DMR1);
        let ccr = self.clock_configs().as_raw();
        let fcr = ral::read_reg!(ral::lpspi, self.lpspi, FCR);

        // Backup enabled state
        let enabled = self.is_enabled();

        // Reset and disable
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, MEN: MEN_0, RST: RST_1);
        while self.is_enabled() {}
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, RST: RST_0);

        // Reset fifos
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, RTF: RTF_1, RRF: RRF_1);

        // Restore settings
        ral::write_reg!(ral::lpspi, self.lpspi, IER, ier);
        ral::write_reg!(ral::lpspi, self.lpspi, DER, der);
        ral::write_reg!(ral::lpspi, self.lpspi, CFGR1, cfgr1);
        ral::write_reg!(ral::lpspi, self.lpspi, DMR0, dmr0);
        ral::write_reg!(ral::lpspi, self.lpspi, DMR1, dmr1);
        ral::write_reg!(ral::lpspi, self.lpspi, CFGR0, cfgr0);
        ral::write_reg!(ral::lpspi, self.lpspi, CCR, ccr);
        ral::write_reg!(ral::lpspi, self.lpspi, FCR, fcr);

        // Restore enabled state
        self.set_enable(enabled);
    }

    /// Set the watermark level for a given direction.
    ///
    /// Returns the watermark level committed to the hardware. This may be different
    /// than the supplied `watermark`, since it's limited by the hardware.
    ///
    /// When `direction == Direction::Rx`, the receive data flag is set whenever the
    /// number of words in the receive FIFO is greater than `watermark`.
    ///
    /// When `direction == Direction::Tx`, the transmit data flag is set whenever the
    /// the number of words in the transmit FIFO is less than, or equal, to `watermark`.
    #[inline]
    pub fn set_watermark(&mut self, direction: Direction, watermark: u8) -> u8 {
        set_watermark(&self.lpspi, direction, watermark)
    }

    /// Recover from a transaction error.
    fn recover_from_error(&mut self) {
        // Resets the peripheral and flushes whatever is in the FIFOs.
        self.soft_reset();

        // Reset the status flags, clearing the error condition for the next use.
        self.clear_status(Status::TRANSMIT_ERROR | Status::RECEIVE_ERROR);
    }

    /// Return the driver's clock configurations.
    ///
    /// These values are decided by calls to [`set_clock_hz`](Disabled::set_clock_hz)
    /// and [`set_clock_configs`](Disabled::set_clock_configs).
    pub fn clock_configs(&self) -> ClockConfigs {
        self.ccr_cache.read_ccr(&self.lpspi)
    }

    /// Produce a transaction that considers bus-managed software state.
    pub(crate) fn bus_transaction<W>(&self, words: &[W]) -> Result<Transaction, LpspiError> {
        let mut transaction = Transaction::new_words(words)?;
        transaction.set_bit_order(self.bit_order());
        transaction.set_mode(self.mode);
        transaction.set_pcs(self.pcs);
        Ok(transaction)
    }
}

bitflags::bitflags! {
    /// Status flags for the LPSPI interface.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Status : u32 {
        /// Module busy flag.
        ///
        /// This flag is read only.
        const BUSY = 1 << 24;

        //
        // Start W1C bits.
        //

        /// Data match flag.
        ///
        /// Indicates that received data has matched one or both of the match
        /// fields. To clear this flag, write this bit to the status register
        /// (W1C).
        const DATA_MATCH = 1 << 13;
        /// Receive error flag.
        ///
        /// Set when the receive FIFO has overflowed. Before clearing this bit,
        /// empty the receive FIFO. Then, write this bit to clear the flag (W1C).
        const RECEIVE_ERROR = 1 << 12;
        /// Transmit error flag.
        ///
        /// Set when the transmit FIFO has underruns. Before clearing this bit,
        /// end the transfer. Then, write this bit to clear the flag (W1C).
        const TRANSMIT_ERROR = 1 << 11;
        /// Transfer complete flag.
        ///
        /// Set when the LPSPI returns to an idle state, and the transmit FIFO
        /// is empty. To clear this flag, write this bit (W1C).
        const TRANSFER_COMPLETE = 1 << 10;
        /// Frame complete flag.
        ///
        /// Set at the end of each frame transfer, when PCS negates. To clear this
        /// flag, write this bit (W1C).
        const FRAME_COMPLETE = 1 << 9;
        /// Word complete flag.
        ///
        /// Set when the last bit of a received word is sampled. To clear this flag, write
        /// this bit (W1C).
        const WORD_COMPLETE = 1 << 8;

        //
        // End W1C bits.
        //

        /// Receive data flag.
        ///
        /// Set when the number of words in the receive FIFO is greater than the watermark.
        /// This flag is read only. To clear the flag, exhaust the receive FIFO.
        const RECEIVE_DATA = 1 << 1;
        /// Transmit data flag.
        ///
        /// Set when the number of words in the transmit FIFO is less than or equal to the
        /// watermark. This flag is read only. TO clear the flag, fill the transmit FIFO.
        const TRANSMIT_DATA = 1 << 0;
    }
}

impl Status {
    const W1C: Self = Self::from_bits_truncate(
        Self::DATA_MATCH.bits()
            | Self::RECEIVE_ERROR.bits()
            | Self::TRANSMIT_ERROR.bits()
            | Self::TRANSFER_COMPLETE.bits()
            | Self::FRAME_COMPLETE.bits()
            | Self::WORD_COMPLETE.bits(),
    );
}

/// The number of words in each FIFO.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct FifoStatus {
    /// Number of words in the receive FIFO.
    pub rxcount: u16,
    /// Number of words in the transmit FIFO.
    pub txcount: u16,
    /// The capacity of the receive FIFO.
    pub rxcap: u16,
    /// The capacity of the transmit FIFO.
    pub txcap: u16,
}

impl FifoStatus {
    /// Indicates if the FIFO is full for the given direction.
    #[inline]
    pub const fn is_full(self, direction: Direction) -> bool {
        match direction {
            Direction::Tx => self.txcount >= self.txcap,
            Direction::Rx => self.rxcount >= self.rxcap,
        }
    }
    /// Indicates if the FIFO is empty for the given direction.
    #[inline]
    const fn is_empty(self, direction: Direction) -> bool {
        0 == match direction {
            Direction::Tx => self.txcount,
            Direction::Rx => self.rxcount,
        }
    }
}

bitflags::bitflags! {
    /// Interrupt flags.
    ///
    /// A high bit indicates that the condition generates an interrupt.
    /// See the status bits for more information.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct Interrupts : u32 {
        /// Data match interrupt enable.
        const DATA_MATCH = 1 << 13;
        /// Receive error interrupt enable.
        const RECEIVE_ERROR = 1 << 12;
        /// Transmit error interrupt enable.
        const TRANSMIT_ERROR = 1 << 11;
        /// Transmit complete interrupt enable.
        const TRANSMIT_COMPLETE = 1 << 10;
        /// Frame complete interrupt enable.
        const FRAME_COMPLETE = 1 << 9;
        /// Word complete interrupt enable.
        const WORD_COMPLETE = 1 << 8;

        /// Receive data interrupt enable.
        const RECEIVE_DATA = 1 << 1;
        /// Transmit data interrupt enable.
        const TRANSMIT_DATA = 1 << 0;
    }
}

#[inline]
fn set_watermark(lpspi: &ral::lpspi::RegisterBlock, direction: Direction, watermark: u8) -> u8 {
    let max_watermark = match direction {
        Direction::Rx => 1 << ral::read_reg!(ral::lpspi, lpspi, PARAM, RXFIFO),
        Direction::Tx => 1 << ral::read_reg!(ral::lpspi, lpspi, PARAM, TXFIFO),
    };

    let watermark = watermark.min(max_watermark - 1);

    match direction {
        Direction::Rx => {
            ral::modify_reg!(ral::lpspi, lpspi, FCR, RXWATER: watermark as u32)
        }
        Direction::Tx => {
            ral::modify_reg!(ral::lpspi, lpspi, FCR, TXWATER: watermark as u32)
        }
    }

    watermark
}

/// An LPSPI peripheral which is temporarily disabled.
pub struct Disabled<'a> {
    lpspi: &'a mut AnyInstance,
    men: bool,
    ccr_cache: &'a mut CcrCache,
}

impl<'a> Disabled<'a> {
    fn new(lpspi: &'a mut AnyInstance, ccr_cache: &'a mut CcrCache) -> Self {
        let men = ral::read_reg!(ral::lpspi, lpspi, CR, MEN == MEN_1);

        // Request disable
        ral::modify_reg!(ral::lpspi, lpspi, CR, MEN: MEN_0);
        // Wait for the driver to finish its current transfer
        // and enter disabled state
        while ral::read_reg!(ral::lpspi, lpspi, CR, MEN == MEN_1) {}
        Self {
            lpspi,
            men,
            ccr_cache,
        }
    }

    /// Set the LPSPI clock speed (Hz).
    ///
    /// `source_clock_hz` is the LPSPI peripheral clock speed. To specify the
    /// peripheral clock, see the [`ccm::lpspi_clk`](crate::ccm::lpspi_clk) documentation.
    pub fn set_clock_hz(&mut self, source_clock_hz: u32, clock_hz: u32) {
        let clock_configs = compute_spi_clock(source_clock_hz, clock_hz);
        self.set_clock_configs(clock_configs);
    }

    /// Set LPSPI timing configurations.
    ///
    /// If you're not sure how to select these timing values, prefer
    /// [`set_clock_hz`](Self::set_clock_hz).
    pub fn set_clock_configs(&mut self, timing: ClockConfigs) {
        self.ccr_cache.update(timing);
        ral::write_reg!(ral::lpspi, self.lpspi, CCR,
            SCKPCS: timing.sckpcs as u32,
            PCSSCK: timing.pcssck as u32,
            DBT: timing.dbt as u32,
            SCKDIV: timing.sckdiv as u32,
        );
    }

    /// Set the sampling point of the LPSPI peripheral.
    ///
    /// When set to `SamplePoint::DelayedEdge`, the LPSPI will sample the input data
    /// on a delayed LPSPI_SCK edge, which improves the setup time when sampling data.
    #[inline]
    pub fn set_sample_point(&mut self, sample_point: SamplePoint) {
        match sample_point {
            SamplePoint::Edge => ral::modify_reg!(ral::lpspi, self.lpspi, CFGR1, SAMPLE: SAMPLE_0),
            SamplePoint::DelayedEdge => {
                ral::modify_reg!(ral::lpspi, self.lpspi, CFGR1, SAMPLE: SAMPLE_1)
            }
        }
    }

    /// Become an LPSPI peripheral.
    ///
    /// By default, the LPSPI driver acts as a controller, driving I/O.
    /// By enabling peripheral functions (`true`), you can accept
    /// and react to another controller's I/O. When you're acting as a
    /// peripheral, you don't control the clock and chip select lines.
    #[inline]
    pub fn set_peripheral_enable(&mut self, enable: bool) {
        ral::modify_reg!(ral::lpspi, self.lpspi, CFGR1, MASTER: !enable as u32);
    }

    /// Set the polarity for the `pcs` hardware chip select.
    ///
    /// By default, all polarities are active low.
    #[inline]
    pub fn set_chip_select_polarity(&mut self, pcs: Pcs, polarity: PcsPolarity) {
        let pcspol = ral::read_reg!(ral::lpspi, self.lpspi, CFGR1, PCSPOL);
        let mask = 1 << pcs as u32;
        let pcspol = if polarity == PcsPolarity::ActiveHigh {
            pcspol | mask
        } else {
            pcspol & !mask
        };
        ral::modify_reg!(ral::lpspi, self.lpspi, CFGR1, PCSPOL: pcspol);
    }
}

impl Drop for Disabled<'_> {
    fn drop(&mut self) {
        ral::modify_reg!(ral::lpspi, self.lpspi, CR, MEN: self.men as u32);
    }
}

impl eh02::blocking::spi::Transfer<u8> for Lpspi {
    type Error = LpspiError;

    fn transfer<'a>(&mut self, words: &'a mut [u8]) -> Result<&'a [u8], Self::Error> {
        self.exchange(words)?;
        self.flush()?;
        Ok(words)
    }
}

impl eh02::blocking::spi::Transfer<u16> for Lpspi {
    type Error = LpspiError;

    fn transfer<'a>(&mut self, words: &'a mut [u16]) -> Result<&'a [u16], Self::Error> {
        self.exchange(words)?;
        self.flush()?;
        Ok(words)
    }
}

impl eh02::blocking::spi::Transfer<u32> for Lpspi {
    type Error = LpspiError;

    fn transfer<'a>(&mut self, words: &'a mut [u32]) -> Result<&'a [u32], Self::Error> {
        self.exchange(words)?;
        self.flush()?;
        Ok(words)
    }
}

impl eh02::blocking::spi::Write<u8> for Lpspi {
    type Error = LpspiError;

    fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
        self.write_no_read(words)?;
        self.flush()?;
        Ok(())
    }
}

impl eh02::blocking::spi::Write<u16> for Lpspi {
    type Error = LpspiError;

    fn write(&mut self, words: &[u16]) -> Result<(), Self::Error> {
        self.write_no_read(words)?;
        self.flush()?;
        Ok(())
    }
}

impl eh02::blocking::spi::Write<u32> for Lpspi {
    type Error = LpspiError;

    fn write(&mut self, words: &[u32]) -> Result<(), Self::Error> {
        self.write_no_read(words)?;
        self.flush()?;
        Ok(())
    }
}

// Not supporting WriteIter right now. Since we don't know how many bytes we're
// going to write, we can't specify the frame size. There might be ways around
// this by playing with CONTC and CONT bits, but we can evaluate that later.

impl eh1::spi::Error for LpspiError {
    fn kind(&self) -> eh1::spi::ErrorKind {
        match self {
            // Doesn't fit the FrameFormat requirements, since
            // that sounds like a runtime check on the receive
            // data, not a check on our transaction.
            Self::FrameSize => eh1::spi::ErrorKind::Other,
            Self::Fifo(Direction::Rx) => eh1::spi::ErrorKind::Overrun,
            // No underrun error in the interface, so go with other.
            Self::Fifo(Direction::Tx) => eh1::spi::ErrorKind::Other,
        }
    }
}

impl eh1::spi::ErrorType for Lpspi {
    type Error = LpspiError;
}

macro_rules! spibus {
    ($ty:ty) => {
        impl eh1::spi::SpiBus<$ty> for Lpspi {
            fn read(&mut self, words: &mut [$ty]) -> Result<(), Self::Error> {
                self.read_no_write(words)?;
                Ok(())
            }

            fn write(&mut self, words: &[$ty]) -> Result<(), Self::Error> {
                self.write_no_read(words)?;
                Ok(())
            }

            fn transfer(&mut self, read: &mut [$ty], write: &[$ty]) -> Result<(), Self::Error> {
                self.exchange_separate(read, write)?;
                Ok(())
            }

            fn transfer_in_place(&mut self, words: &mut [$ty]) -> Result<(), Self::Error> {
                self.exchange(words)?;
                Ok(())
            }

            fn flush(&mut self) -> Result<(), Self::Error> {
                Lpspi::flush(self)?;
                Ok(())
            }
        }
    };
}
spibus!(u8);
spibus!(u16);
spibus!(u32);

/// Describes SPI words that can participate in transactions.
trait Word: Copy + Into<u32> + TryFrom<u32> {
    /// The bitpattern for the dumy result.
    const DUMMY: Self;

    /// Repeatedly call `provider` to produce yourself,
    /// then turn yourself into a LPSPI word.
    fn pack_word(bit_order: BitOrder, provider: impl FnMut() -> Option<Self>) -> u32;

    /// Given a word, deconstruct the word and call the
    /// `sink` with those components. `valid_bytes` conveys
    /// how many bytes in `word` are valid. It's never more
    /// than four, and it's never zero.
    fn unpack_word(word: u32, bit_order: BitOrder, valid_bytes: usize, sink: impl FnMut(Self));
}

impl Word for u8 {
    const DUMMY: u8 = u8::MAX;

    fn pack_word(bit_order: BitOrder, mut provider: impl FnMut() -> Option<Self>) -> u32 {
        let mut word = 0;
        match bit_order {
            BitOrder::Msb => {
                for _ in 0..4 {
                    if let Some(byte) = provider() {
                        word <<= 8;
                        word |= u32::from(byte);
                    }
                }
            }
            BitOrder::Lsb => {
                for offset in 0..4 {
                    if let Some(byte) = provider() {
                        word |= u32::from(byte) << (8 * offset);
                    }
                }
            }
        }

        word
    }
    fn unpack_word(word: u32, bit_order: BitOrder, valid_bytes: usize, mut sink: impl FnMut(Self)) {
        let mut offsets = [0usize, 8, 16, 24];
        let valid = &mut offsets[..valid_bytes];
        if matches!(bit_order, BitOrder::Msb) {
            valid.reverse();
        }
        for offset in valid {
            sink((word >> *offset) as u8);
        }
    }
}

impl Word for u16 {
    const DUMMY: u16 = u16::MAX;

    fn pack_word(bit_order: BitOrder, mut provider: impl FnMut() -> Option<Self>) -> u32 {
        let mut word = 0;
        match bit_order {
            BitOrder::Msb => {
                for _ in 0..2 {
                    if let Some(half) = provider() {
                        word <<= 16;
                        word |= u32::from(half);
                    }
                }
            }
            BitOrder::Lsb => {
                for offset in 0..2 {
                    if let Some(half) = provider() {
                        word |= u32::from(half) << (16 * offset);
                    }
                }
            }
        }

        word
    }
    fn unpack_word(word: u32, bit_order: BitOrder, valid_bytes: usize, mut sink: impl FnMut(Self)) {
        let mut offsets = [0usize, 16];
        let valid = &mut offsets[..valid_bytes / 2];

        if matches!(bit_order, BitOrder::Msb) {
            valid.reverse();
        }

        for offset in valid {
            sink((word >> *offset) as u16);
        }
    }
}

impl Word for u32 {
    const DUMMY: u32 = u32::MAX;
    fn pack_word(_: BitOrder, mut provider: impl FnMut() -> Option<Self>) -> u32 {
        provider().unwrap_or(0)
    }
    fn unpack_word(word: u32, _: BitOrder, _: usize, mut sink: impl FnMut(Self)) {
        sink(word)
    }
}

/// Generalizes how we prepare LPSPI words for transmit.
trait TransmitData {
    /// Get the next word for the transmit FIFO.
    ///
    /// If you're out of words, return 0.
    fn next_word(&mut self, bit_order: BitOrder) -> u32;
}

/// Generalizes how we save LPSPI data into memory.
trait ReceiveData {
    /// Invoked each time we read data from the queue.
    fn next_word(&mut self, bit_order: BitOrder, word: u32);
}

/// Transmit data from a buffer.
struct TransmitBuffer<'a, W> {
    /// The read position.
    ptr: *const W,
    /// At the end of the buffer.
    end: *const W,
    /// Number of extra dummy elements,
    /// of type `W`, to return once the
    /// buffer is exhausted.
    dummies: usize,
    _buffer: PhantomData<&'a [W]>,
}

impl<'a, W> TransmitBuffer<'a, W>
where
    W: Word,
{
    fn new(buffer: &'a [W]) -> Self {
        // Safety: pointer offset math meets expectations.
        unsafe { Self::from_raw(buffer.as_ptr(), buffer.len()) }
    }

    fn with_dummies(buffer: &'a [W], dummies: usize) -> Self {
        // Safety: pointer offset math meets expectations.
        let mut this = unsafe { Self::from_raw(buffer.as_ptr(), buffer.len()) };
        this.dummies = dummies;
        this
    }

    /// # Safety
    ///
    /// `ptr + len` must be in bounds, or at the end of the
    /// allocation.
    unsafe fn from_raw(ptr: *const W, len: usize) -> Self {
        Self {
            ptr,
            // Safety: caller upholds contract that ptr + len
            // must be in bounds, or at the end.
            end: unsafe { ptr.add(len) },
            dummies: 0,
            _buffer: PhantomData,
        }
    }

    /// Read the next element from the buffer, or a
    /// dummy value.
    fn next_read(&mut self) -> Option<W> {
        // Safety: read the next word only if we're in bounds.
        unsafe {
            (!core::ptr::eq(self.ptr, self.end)).then(|| {
                let word = self.ptr.read();
                self.ptr = self.ptr.add(1);
                word
            })
        }
        .or_else(|| {
            (self.dummies > 0).then(|| {
                self.dummies = self.dummies.saturating_sub(1);
                W::DUMMY
            })
        })
    }
}

impl<W> TransmitData for TransmitBuffer<'_, W>
where
    W: Word,
{
    fn next_word(&mut self, bit_order: BitOrder) -> u32 {
        W::pack_word(bit_order, || self.next_read())
    }
}

/// Receive data into a buffer.
struct ReceiveBuffer<'a, W> {
    /// The write position.
    ptr: *mut W,
    /// At the end of the buffer.
    end: *const W,
    /// Number of `W`s that are expected
    /// to be discarded.
    discards: usize,
    _buffer: PhantomData<&'a [W]>,
}

impl<W> ReceiveBuffer<'_, W>
where
    W: Word,
{
    fn new(buffer: &mut [W]) -> Self {
        // Safety: pointer offset math meets expectations.
        unsafe { Self::from_raw(buffer.as_mut_ptr(), buffer.len()) }
    }

    fn with_discards(buffer: &mut [W], discards: usize) -> Self {
        // Safety: pointer offset math meets expectations.
        let mut this = unsafe { Self::from_raw(buffer.as_mut_ptr(), buffer.len()) };
        this.discards = discards;
        this
    }

    /// # Safety
    ///
    /// `ptr + len` must be in bounds, or at the end of the
    /// allocation.
    unsafe fn from_raw(ptr: *mut W, len: usize) -> Self {
        Self {
            ptr,
            // Safety: caller upholds contract that ptr + len
            // must be in bounds, or at the end.
            end: unsafe { ptr.cast_const().add(len) },
            discards: 0,
            _buffer: PhantomData,
        }
    }

    /// Put the next element into the buffer.
    fn next_write(&mut self, elem: W) {
        // Safety: write the next word only if we're in bounds.
        // Words are primitive types; we don't need to execute
        // a drop when we overwrite a value in memory.
        unsafe {
            if !core::ptr::eq(self.ptr.cast_const(), self.end) {
                self.ptr.write(elem);
                self.ptr = self.ptr.add(1);
            }
        }
    }

    fn array_len(&self) -> usize {
        // Safety: end and ptr derive from the same allocation.
        // We always update ptr in multiples of it's object type.
        // The end pointer is always at a higher address in memory.
        unsafe { self.end.byte_offset_from(self.ptr) as _ }
    }
}

impl<W> ReceiveData for ReceiveBuffer<'_, W>
where
    W: Word,
{
    fn next_word(&mut self, bit_order: BitOrder, word: u32) {
        let mut valid_bytes = self.array_len().min(size_of_val(&word));
        while valid_bytes < size_of_val(&word) && self.discards != 0 {
            valid_bytes = valid_bytes.saturating_add(size_of::<W>());
            self.discards = self.discards.saturating_sub(1);
        }
        W::unpack_word(word, bit_order, valid_bytes, |elem| self.next_write(elem));
    }
}

/// Computes how may Ws fit inside a LPSPI word.
const fn per_word<W: Word>() -> usize {
    core::mem::size_of::<u32>() / core::mem::size_of::<W>()
}

/// Computes how many u32 words we need to transact this buffer.
const fn word_count<W: Word>(words: &[W]) -> usize {
    words.len().div_ceil(per_word::<W>())
}

/// Creates the transmit and receive buffer objects for an
/// in-place transfer.
fn transfer_in_place<W: Word>(buffer: &mut [W]) -> (TransmitBuffer<'_, W>, ReceiveBuffer<'_, W>) {
    // Safety: pointer math meets expectation. This produces
    // a mutable and immutable pointer to the same mutable buffer.
    // Module inspection shows that these pointers never become
    // references. We maintain the lifetime across both objects,
    // so the buffer isn't dropped.
    unsafe {
        let len = buffer.len();
        let ptr = buffer.as_mut_ptr();
        (
            TransmitBuffer::from_raw(ptr, len),
            ReceiveBuffer::from_raw(ptr, len),
        )
    }
}

/// Tests try to approximate the way we'll use TransmitBuffer and ReceiveBuffer
/// in firmware. Consider running these with miri to evaluate unsafe usages.
#[cfg(test)]
mod tests {
    #[test]
    fn transfer_in_place_interleaved_read_write_u32() {
        const BUFFER: [u32; 9] = [42u32, 43, 44, 45, 46, 47, 48, 49, 50];
        let mut buffer = BUFFER;
        let (mut tx, mut rx) = super::transfer_in_place(&mut buffer);

        for elem in BUFFER {
            assert_eq!(elem, tx.next_read().unwrap());
            rx.next_write(elem + 1);
        }

        assert_eq!(buffer, [43, 44, 45, 46, 47, 48, 49, 50, 51]);
    }

    #[test]
    fn transfer_in_place_interleaved_write_read_u32() {
        const BUFFER: [u32; 9] = [42u32, 43, 44, 45, 46, 47, 48, 49, 50];
        let mut buffer = BUFFER;
        let (mut tx, mut rx) = super::transfer_in_place(&mut buffer);

        for elem in BUFFER {
            rx.next_write(elem + 1);
            assert_eq!(elem + 1, tx.next_read().unwrap());
        }

        assert_eq!(buffer, [43, 44, 45, 46, 47, 48, 49, 50, 51]);
    }

    #[test]
    fn transfer_in_place_bulk_read_write_u32() {
        const BUFFER: [u32; 9] = [42u32, 43, 44, 45, 46, 47, 48, 49, 50];
        let mut buffer = BUFFER;
        let (mut tx, mut rx) = super::transfer_in_place(&mut buffer);

        for elem in BUFFER {
            assert_eq!(elem, tx.next_read().unwrap());
        }
        for elem in BUFFER {
            rx.next_write(elem + 1);
        }

        assert_eq!(buffer, [43, 44, 45, 46, 47, 48, 49, 50, 51]);
    }

    #[test]
    fn transfer_in_place_bulk_write_read_u32() {
        const BUFFER: [u32; 9] = [42u32, 43, 44, 45, 46, 47, 48, 49, 50];
        let mut buffer = BUFFER;
        let (mut tx, mut rx) = super::transfer_in_place(&mut buffer);

        for elem in BUFFER {
            rx.next_write(elem + 1);
        }
        for elem in BUFFER {
            assert_eq!(elem + 1, tx.next_read().unwrap());
        }

        assert_eq!(buffer, [43, 44, 45, 46, 47, 48, 49, 50, 51]);
    }

    #[test]
    fn transmit_buffer() {
        use super::{BitOrder::*, TransmitBuffer, TransmitData};

        //
        // u32
        //
        // This is the easiest to understand w.r.t. the bit order, since this is the natural word
        // size of the peripheral. No matter the bit order, we produce the same word for the TX
        // FIFO. The hardware handles the MSB or LSB transform.

        let mut tx = TransmitBuffer::new(&[0xDEADBEEFu32, 0xAD1CAC1D]);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0xAD1CAC1D);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEADBEEFu32, 0xAD1CAC1D]);
        assert_eq!(tx.next_word(Lsb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Lsb), 0xAD1CAC1D);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEADBEEFu32, 0xAD1CAC1D], 1);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0xAD1CAC1D);
        assert_eq!(tx.next_word(Msb), u32::MAX);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEADBEEFu32, 0xAD1CAC1D], 1);
        assert_eq!(tx.next_word(Lsb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Lsb), 0xAD1CAC1D);
        assert_eq!(tx.next_word(Lsb), u32::MAX);
        assert_eq!(tx.next_word(Lsb), 0);

        //
        // u8
        //
        // If the user prefers u8 words, then we should pack the bytes into a u32 such that the
        // hardware's MSB/LSB transform maintains the (literal) byte order.

        let mut tx = TransmitBuffer::new(&[0xDEu8, 0xAD, 0xBE, 0xEF, 0xA5, 0x00, 0x1D]);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0x00A5001D);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEu8, 0xAD, 0xBE, 0xEF, 0xA5, 0x00, 0x1D], 1);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0xA5001DFF);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEu8, 0xAD, 0xBE, 0xEF, 0xA5, 0x00, 0x1D]);
        assert_eq!(tx.next_word(Lsb), 0xEFBEADDE);
        assert_eq!(tx.next_word(Lsb), 0x001D00A5);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEu8, 0xAD, 0xBE, 0xEF, 0xA5, 0x00, 0x1D], 1);
        assert_eq!(tx.next_word(Lsb), 0xEFBEADDE);
        assert_eq!(tx.next_word(Lsb), 0xFF1D00A5);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEu8, 0xAD, 0xBE, 0xEF]);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEu8, 0xAD, 0xBE, 0xEF]);
        assert_eq!(tx.next_word(Lsb), 0xEFBEADDE);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEu8, 0xAD, 0xBE]);
        assert_eq!(tx.next_word(Msb), 0x00DEADBE);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEu8, 0xAD, 0xBE], 2);
        assert_eq!(tx.next_word(Msb), 0xDEADBEFF);
        assert_eq!(tx.next_word(Msb), 0xFF);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEu8, 0xAD, 0xBE]);
        assert_eq!(tx.next_word(Lsb), 0x00BEADDE);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEu8, 0xAD, 0xBE], 2);
        assert_eq!(tx.next_word(Lsb), 0xFFBEADDE);
        assert_eq!(tx.next_word(Lsb), 0xFF);
        assert_eq!(tx.next_word(Lsb), 0);

        //
        // u16
        //
        // Same goes here: we should combine u16s such that the hardware transfers elements
        // in order while applying the MSB/LSB transform on each u16.

        let mut tx = TransmitBuffer::new(&[0xDEADu16, 0xBEEF, 0xA5A5]);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0x0000A5A5);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEADu16, 0xBEEF, 0xA5A5], 3);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0xA5A5FFFF);
        assert_eq!(tx.next_word(Msb), u32::MAX);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEADu16, 0xBEEF, 0xA5A5]);
        assert_eq!(tx.next_word(Lsb), 0xBEEFDEAD);
        assert_eq!(tx.next_word(Lsb), 0x0000A5A5);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::with_dummies(&[0xDEADu16, 0xBEEF, 0xA5A5], 3);
        assert_eq!(tx.next_word(Lsb), 0xBEEFDEAD);
        assert_eq!(tx.next_word(Lsb), 0xFFFFA5A5);
        assert_eq!(tx.next_word(Lsb), u32::MAX);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEADu16, 0xBEEF]);
        assert_eq!(tx.next_word(Msb), 0xDEADBEEF);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEADu16, 0xBEEF]);
        assert_eq!(tx.next_word(Lsb), 0xBEEFDEAD);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEADu16]);
        assert_eq!(tx.next_word(Msb), 0x0000DEAD);
        assert_eq!(tx.next_word(Msb), 0);
        assert_eq!(tx.next_word(Msb), 0);

        let mut tx = TransmitBuffer::new(&[0xDEADu16]);
        assert_eq!(tx.next_word(Lsb), 0x0000DEAD);
        assert_eq!(tx.next_word(Lsb), 0);
        assert_eq!(tx.next_word(Lsb), 0);
    }

    #[test]
    fn receive_buffer() {
        // See notes in transmit_buffer test to understand MSB and LSB
        // transformations.

        use super::{BitOrder::*, ReceiveBuffer, ReceiveData};

        //
        // u8
        //

        let mut buffer = [0u8; 9];
        let mut rx = ReceiveBuffer::new(&mut buffer);
        rx.next_word(Msb, 0xDEADBEEF);
        rx.next_word(Msb, 0xAD1CAC1D);
        rx.next_word(Msb, 0x04030201);
        rx.next_word(Msb, 0x55555555);
        assert_eq!(
            buffer,
            [0xDE, 0xAD, 0xBE, 0xEF, 0xAD, 0x1C, 0xAC, 0x1D, 0x01]
        );

        let mut buffer = [0u8; 9];
        let mut rx = ReceiveBuffer::with_discards(&mut buffer, 1);
        rx.next_word(Msb, 0xDEADBEEF);
        rx.next_word(Msb, 0xAD1CAC1D);
        rx.next_word(Msb, 0x04030201);
        rx.next_word(Msb, 0x55555555);
        assert_eq!(
            buffer,
            [0xDE, 0xAD, 0xBE, 0xEF, 0xAD, 0x1C, 0xAC, 0x1D, 0x02]
        );

        let mut buffer = [0u8; 9];
        let mut rx = ReceiveBuffer::with_discards(&mut buffer, 2);
        rx.next_word(Msb, 0xDEADBEEF);
        rx.next_word(Msb, 0xAD1CAC1D);
        rx.next_word(Msb, 0x04030201);
        rx.next_word(Msb, 0x55555555);
        assert_eq!(
            buffer,
            [0xDE, 0xAD, 0xBE, 0xEF, 0xAD, 0x1C, 0xAC, 0x1D, 0x03]
        );

        let mut buffer = [0u8; 9];
        let mut rx = ReceiveBuffer::new(&mut buffer);
        rx.next_word(Lsb, 0xDEADBEEF);
        rx.next_word(Lsb, 0xAD1CAC1D);
        rx.next_word(Lsb, 0x04030201);
        rx.next_word(Lsb, 0x55555555);
        assert_eq!(
            buffer,
            [0xEF, 0xBE, 0xAD, 0xDE, 0x1D, 0xAC, 0x1C, 0xAD, 0x01]
        );

        let mut buffer = [0u8; 9];
        let mut rx = ReceiveBuffer::with_discards(&mut buffer, 1);
        rx.next_word(Lsb, 0xDEADBEEF);
        rx.next_word(Lsb, 0xAD1CAC1D);
        rx.next_word(Lsb, 0x04030201);
        rx.next_word(Lsb, 0x55555555);
        assert_eq!(
            buffer,
            [0xEF, 0xBE, 0xAD, 0xDE, 0x1D, 0xAC, 0x1C, 0xAD, 0x01]
        );

        let mut buffer = [0u8; 9];
        let mut rx = ReceiveBuffer::with_discards(&mut buffer, 2);
        rx.next_word(Lsb, 0xDEADBEEF);
        rx.next_word(Lsb, 0xAD1CAC1D);
        rx.next_word(Lsb, 0x04030201);
        rx.next_word(Lsb, 0x55555555);
        assert_eq!(
            buffer,
            [0xEF, 0xBE, 0xAD, 0xDE, 0x1D, 0xAC, 0x1C, 0xAD, 0x01]
        );

        //
        // u16
        //

        let mut buffer = [0u16; 5];
        let mut rx = ReceiveBuffer::new(&mut buffer);
        rx.next_word(Msb, 0xDEADBEEF);
        rx.next_word(Msb, 0xAD1CAC1D);
        rx.next_word(Msb, 0x04030201);
        rx.next_word(Msb, 0x55555555);
        assert_eq!(buffer, [0xDEAD, 0xBEEF, 0xAD1C, 0xAC1D, 0x0201]);

        let mut buffer = [0u16; 5];
        let mut rx = ReceiveBuffer::with_discards(&mut buffer, 1);
        rx.next_word(Msb, 0xDEADBEEF);
        rx.next_word(Msb, 0xAD1CAC1D);
        rx.next_word(Msb, 0x04030201);
        rx.next_word(Msb, 0x55555555);
        assert_eq!(buffer, [0xDEAD, 0xBEEF, 0xAD1C, 0xAC1D, 0x0403]);

        let mut buffer = [0u16; 5];
        let mut rx = ReceiveBuffer::new(&mut buffer);
        rx.next_word(Lsb, 0xDEADBEEF);
        rx.next_word(Lsb, 0xAD1CAC1D);
        rx.next_word(Lsb, 0x04030201);
        rx.next_word(Lsb, 0x55555555);
        assert_eq!(buffer, [0xBEEF, 0xDEAD, 0xAC1D, 0xAD1C, 0x0201]);

        let mut buffer = [0u16; 5];
        let mut rx = ReceiveBuffer::with_discards(&mut buffer, 1);
        rx.next_word(Lsb, 0xDEADBEEF);
        rx.next_word(Lsb, 0xAD1CAC1D);
        rx.next_word(Lsb, 0x04030201);
        rx.next_word(Lsb, 0x55555555);
        assert_eq!(buffer, [0xBEEF, 0xDEAD, 0xAC1D, 0xAD1C, 0x0201]);

        //
        // u32
        //

        let mut buffer = [0u32; 3];
        let mut rx = ReceiveBuffer::new(&mut buffer);
        rx.next_word(Msb, 0xDEADBEEF);
        rx.next_word(Msb, 0xAD1CAC1D);
        rx.next_word(Msb, 0x77777777);
        rx.next_word(Msb, 0x55555555);
        assert_eq!(buffer, [0xDEADBEEF, 0xAD1CAC1D, 0x77777777]);

        let mut buffer = [0u32; 3];
        let mut rx = ReceiveBuffer::new(&mut buffer);
        rx.next_word(Lsb, 0xDEADBEEF);
        rx.next_word(Lsb, 0xAD1CAC1D);
        rx.next_word(Lsb, 0x77777777);
        rx.next_word(Lsb, 0x55555555);
        assert_eq!(buffer, [0xDEADBEEF, 0xAD1CAC1D, 0x77777777]);
    }

    #[test]
    fn transaction_frame_sizes() {
        assert!(super::Transaction::new_words(&[1u8]).is_ok());
        assert!(super::Transaction::new_words(&[1u8, 2]).is_ok());
        assert!(super::Transaction::new_words(&[1u8, 2, 3]).is_ok());
        assert!(super::Transaction::new_words(&[1u8, 2, 3, 4]).is_ok());
        assert!(super::Transaction::new_words(&[1u8, 2, 3, 4, 5]).is_ok());

        assert!(super::Transaction::new_words(&[1u16]).is_ok());
        assert!(super::Transaction::new_words(&[1u16, 2]).is_ok());
        assert!(super::Transaction::new_words(&[1u16, 2, 3]).is_ok());
        assert!(super::Transaction::new_words(&[1u16, 2, 3, 4]).is_ok());
        assert!(super::Transaction::new_words(&[1u16, 2, 3, 4, 5]).is_ok());

        assert!(super::Transaction::new_words(&[1u32]).is_ok());
        assert!(super::Transaction::new_words(&[1u32, 2]).is_ok());
        assert!(super::Transaction::new_words(&[1u32, 2, 3]).is_ok());
        assert!(super::Transaction::new_words(&[1u32, 2, 3, 4]).is_ok());
        assert!(super::Transaction::new_words(&[1u32, 2, 3, 4, 5]).is_ok());

        assert!(super::Transaction::new(7).is_err());
        assert!(super::Transaction::new(8).is_ok());
        assert!(super::Transaction::new(9).is_ok());
        assert!(super::Transaction::new(31).is_ok());
        assert!(super::Transaction::new(32).is_ok());
        assert!(super::Transaction::new(33).is_err());
        assert!(super::Transaction::new(34).is_ok());
        assert!(super::Transaction::new(95).is_ok());
        assert!(super::Transaction::new(96).is_ok());
        assert!(super::Transaction::new(97).is_err());
        assert!(super::Transaction::new(98).is_ok());
    }
}
