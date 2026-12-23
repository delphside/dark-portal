//! Product settings of the *screen* area
//! (`docs/5.4.1-configuration.md`).

use crate::types::COPPER_PER_GOLD;

/// "usual price window": 14 days.
pub const USUAL_PRICE_WINDOW_DAYS: u32 = 14;

/// "least hours for a usual price": 72 counting hours.
pub const LEAST_USUAL_PRICE_HOURS: u32 = 72;

/// "auction cut": 5% of the sale price.
pub const AUCTION_CUT_PERCENT: u32 = 5;

/// "least margin": 5% of the usual price.
pub const LEAST_MARGIN_PERCENT: u32 = 5;

/// "least gold sold per hour": 100 gold, in copper.
pub const LEAST_COPPER_PER_HOUR: u64 = 100 * COPPER_PER_GOLD;

/// "lasting dip share": 10% of the hours compared.
pub const LASTING_DIP_PERCENT: u32 = 10;
