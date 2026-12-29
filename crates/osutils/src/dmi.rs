use std::{fs, path::Path};

use anyhow::{Context, Error};

use sysdefs::osuuid::OsUuid;

const PRODUCT_UUID_FILE: &str = "/sys/class/dmi/id/product_uuid";

/// Reads the host's DMI product UUID, trimming surrounding whitespace.
pub fn get_product_uuid() -> Result<OsUuid, Error> {
    get_product_uuid_inner(PRODUCT_UUID_FILE)
}

fn get_product_uuid_inner(path: impl AsRef<Path>) -> Result<OsUuid, Error> {
    let path = path.as_ref();
    let contents = fs::read_to_string(path)
        .with_context(|| format!("Failed to read product UUID from '{}'", path.display()))?;
    Ok(OsUuid::from(contents.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{Error as IoError, ErrorKind};

    #[test]
    fn product_uuid_reads_and_trims_uuid_and_relaxed_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("product_uuid");

        fs::write(&path, " \t12345678-1234-1234-1234-123456789abc\n").unwrap();
        let uuid = get_product_uuid_inner(&path).unwrap();
        assert!(matches!(uuid, OsUuid::Uuid(_)));
        assert_eq!(uuid.to_string(), "12345678-1234-1234-1234-123456789abc");

        fs::write(&path, " \n 1234-ABCD \t\n").unwrap();
        assert_eq!(
            get_product_uuid_inner(&path).unwrap(),
            OsUuid::Relaxed("1234-ABCD".to_string())
        );

        fs::write(&path, " \n\t").unwrap();
        assert_eq!(
            get_product_uuid_inner(&path).unwrap(),
            OsUuid::Relaxed(String::new())
        );
    }

    #[test]
    fn product_uuid_reports_read_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing");
        let error = get_product_uuid_inner(&path).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert_eq!(
            error.downcast_ref::<IoError>().unwrap().kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn product_uuid_uses_dmi_sysfs_path() {
        assert_eq!(PRODUCT_UUID_FILE, "/sys/class/dmi/id/product_uuid");
    }
}
