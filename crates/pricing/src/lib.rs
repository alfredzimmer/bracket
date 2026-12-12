//! Range-bet pricing for Bracket, shared by the server and (through `pricing-wasm`) the browser, so the screen and
//! the server always agree. Pure maths: no I/O, no clock.
//!
//! - [`options`]: options-backed ranges priced off a venue's option chain (fair value, condors, book, skew).
//! - [`model`]: the practice markets' flat-vol lognormal model.
//! - [`markets`]: assets and practice expiry schedules.
//! - [`types`]: the JSON API types.

pub mod fmt;
pub mod markets;
pub mod model;
pub mod options;
pub mod types;
