//! Parse Git date expressions and represent timestamps with an offset.
//!
//! Absolute dates and relative expressions use the component grammar from Git's `date.c`.
//! Jiff handles civil dates, durations, and timezones. The `gix-date` test fixture
//! `generate_git_date_baseline.sh` includes every parsing case from Git's `t0006-date.sh`
//! and records the reason and expected result for intentional differences.
//!
//! A month before March 31 stays in February, and `last Thursday` selects a Thursday even
//! after a month adjustment. Local clocks use the target date's DST rules, so `today` begins
//! at local midnight. Explicit offsets retain seconds, including `+01:02:03`, and `-0001`
//! means minus one minute. Malformed offsets and invalid calendar dates produce errors.
//! See [`parse()`] for the syntax and reference-time rules.
//!
//! ## Examples
//!
//! ```
//! # fn main() -> gix_error::TestResult {
//! use gix_date::{
//!     parse,
//!     parse_header,
//!     time::{format, Format},
//! };
//!
//! let time = parse("Thu, 18 Aug 2022 12:45:06 +0800", None)?;
//! assert_eq!(time.offset, 8 * 60 * 60);
//! assert_eq!(time.format(Format::Raw)?, "1660797906 +0800");
//! assert_eq!(time.format(Format::Custom(format::ISO8601))?, "2022-08-18 12:45:06 +0800");
//!
//! let from_header = parse_header("1660797906 +0800").expect("a valid raw Git timestamp");
//! assert_eq!(from_header, time);
//! # Ok(())
//! # }
//! ```
//! ## Feature Flags
#![cfg_attr(
    all(doc, feature = "document-features"),
    doc = ::document_features::document_features!()
)]
#![cfg_attr(all(doc, feature = "document-features"), feature(doc_cfg))]
#![deny(missing_docs, unsafe_code)]
///
pub mod time;

///
pub mod parse;
pub use jiff::ZonedDateTime;
pub use parse::function::{parse, parse_header};

/// A timestamp with timezone.
#[derive(Default, PartialEq, Eq, Debug, Hash, Ord, PartialOrd, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Time {
    /// The seconds that have passed since UNIX epoch. This makes it UTC, or `<seconds>+0000`.
    pub seconds: SecondsSinceUnixEpoch,
    /// The offset from UTC in seconds, negative to the west of UTC.
    pub offset: OffsetInSeconds,
}

/// The number of seconds since the Unix epoch. Negative values represent earlier times.
pub type SecondsSinceUnixEpoch = i64;
/// time offset in seconds.
pub type OffsetInSeconds = i32;
