use std::{fs, path::Path};

use anyhow::{Context, Error};
use sysdefs::osuuid::OsUuid;

const PRODUCT_UUID_FILE: &str = "/sys/class/dmi/id/product_uuid";

/// Reads the local machine's DMI product UUID.
pub fn read_product_uuid() -> Result<OsUuid, Error> {
    read_product_uuid_from(PRODUCT_UUID_FILE)
}

fn read_product_uuid_from(path: impl AsRef<Path>) -> Result<OsUuid, Error> {
    let path = path.as_ref();
    let value = fs::read_to_string(path)
        .with_context(|| format!("Failed to read product UUID from '{}'", path.display()))?;
    Ok(value.trim().to_string().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_trimmed_product_uuid_from_file() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("product_uuid");
        fs::write(&path, " \n12345678-1234-5678-90ab-cdef01234567\t\n")
            .expect("failed to write test file");

        assert_eq!(
            read_product_uuid_from(&path).expect("should read product UUID"),
            OsUuid::from("12345678-1234-5678-90ab-cdef01234567")
        );
    }

    #[test]
    fn returns_error_when_product_uuid_file_cannot_be_read() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("missing-product-uuid");

        let error = read_product_uuid_from(&path).unwrap_err();

        assert!(error.to_string().contains("product UUID"));
    }
}
