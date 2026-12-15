//! Parsers vendored from cros-codecs 0.0.6 (ChromeOS, BSD-3-Clause) for fixes the published
//! crate lacks; each change is marked "retina:". The H.264 parser and DPB are used from the
//! crate as they are.

pub mod av1;
pub mod bits;
pub mod h265;
