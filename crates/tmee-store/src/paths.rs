use std::path::PathBuf;

use crate::{Error, Result};

fn app_support() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| Error::NotFound("HOME is not set".into()))?;
    Ok(PathBuf::from(home).join("Library/Application Support/Tmee"))
}

/// `~/Library/Application Support/Tmee/tmee.sqlite`
pub fn default_db_path() -> Result<PathBuf> {
    Ok(app_support()?.join("tmee.sqlite"))
}

/// `~/Library/Application Support/Tmee/Library`
pub fn default_media_root() -> Result<PathBuf> {
    Ok(app_support()?.join("Library"))
}
