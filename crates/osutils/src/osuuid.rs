use std::{fs, path::Path};

use anyhow::{Context, Error};

use sysdefs::osuuid::OsUuid;

const PRODUCT_UUID_FILE: &str = "/sys/class/dmi/id/product_uuid";

/// Reads the system's DMI product UUID.
pub fn read_product_uuid() -> Result<OsUuid, Error> {
    read_product_uuid_inner(PRODUCT_UUID_FILE)
}

fn read_product_uuid_inner(path: impl AsRef<Path>) -> Result<OsUuid, Error> {
    let path = path.as_ref();
    let contents = fs::read_to_string(path)
        .with_context(|| format!("Failed to read product UUID from '{}'", path.display()))?;
    Ok(OsUuid::from(contents.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use uuid::Uuid;

    #[test]
    fn read_product_uuid_inner_trims_file_contents() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("product_uuid");
        fs::write(&path, "  01234567-89AB-CDEF-0123-456789ABCDEF \n")
            .expect("failed to write test file");

        assert_eq!(
            read_product_uuid_inner(&path).expect("should read product UUID"),
            OsUuid::Uuid(
                Uuid::parse_str("01234567-89ab-cdef-0123-456789abcdef")
                    .expect("test UUID should parse")
            )
        );
    }

    #[test]
    fn read_product_uuid_inner_preserves_trimmed_relaxed_text() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("product_uuid");
        fs::write(&path, "  MixedCase-identity \n").expect("failed to write test file");

        assert_eq!(
            read_product_uuid_inner(&path).expect("should read product UUID"),
            OsUuid::Relaxed("MixedCase-identity".to_string())
        );
    }

    #[test]
    fn read_product_uuid_inner_returns_error_when_file_is_missing() {
        let dir = tempfile::tempdir().expect("failed to create temp dir");
        let path = dir.path().join("missing_product_uuid");

        let error = read_product_uuid_inner(&path).expect_err("missing file should fail");

        assert!(error.to_string().contains("Failed to read product UUID"));
    }
}
