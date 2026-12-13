//! What the two upload units (`cv_import`, `cv_analysis`) share: the PDF as their controllers take
//! it, and the key their rows' `extracted_text` is encrypted with (`encrypts :extracted_text`).
//!
//! Rust writes the column only with the key Rails uses: the one it derives from
//! `SECRET_KEY_BASE` (`rails_session::ArEncryption`), which Rails uses while its credentials hold
//! no `active_record_encryption.primary_key` (`rails_session::derived_column_keys`). Otherwise
//! the units stay off.

use std::path::Path;
use std::sync::Arc;

use super::AiWrites;
use crate::rails_session::{ArEncryption, derived_column_keys};
use crate::units::multipart::Upload;
use crate::units::writes::Write;

/// The controllers' `10.megabytes`.
pub const MAX_PDF: usize = 10 * 1024 * 1024;

/// The AI writes and the column key, for the upload units.
pub struct Uploads {
    pub ai: Arc<AiWrites>,
    pub encryption: ArEncryption,
}

impl Uploads {
    /// `Err` when Rust cannot encrypt as Rails does: no `SECRET_KEY_BASE`, or credentials with
    /// keys of their own (or that Rust cannot read).
    pub fn load(root: &Path, ai: Arc<AiWrites>) -> Result<Self, String> {
        derived_column_keys(root, super::RAILS_ENV, |name| std::env::var(name).ok())?;
        Ok(Self {
            ai,
            encryption: ArEncryption::from_env()?,
        })
    }
}

/// `params[:pdf_file]` when it is the body's file (a query or field of that name is Rails').
pub fn pdf_file(write: &Write) -> Option<&Upload> {
    write
        .upload
        .as_ref()
        .filter(|upload| upload.name == "pdf_file")
}
