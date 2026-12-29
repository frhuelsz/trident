use std::{
    fs,
    io::ErrorKind as IoErrorKind,
    path::{Path, PathBuf},
};

use log::debug;

use trident_api::{
    constants::{AGENT_CONFIG_PATH, TRIDENT_DATASTORE_PATH_DEFAULT},
    error::{InvalidInputError, TridentError},
};

pub struct AgentConfig {
    datastore: PathBuf,
}

impl AgentConfig {
    /// Load the AgentConfig from the default configuration file.
    pub fn load() -> Result<Self, TridentError> {
        Self::load_from_path(AGENT_CONFIG_PATH)
    }

    fn load_from_path(path: impl AsRef<Path>) -> Result<Self, TridentError> {
        let path = path.as_ref();
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == IoErrorKind::NotFound => {
                // A missing file is the only read failure that uses defaults.
                debug!(
                    "Agent configuration file not found at {}, using defaults",
                    path.display()
                );
                return Ok(Self {
                    datastore: TRIDENT_DATASTORE_PATH_DEFAULT.into(),
                });
            }
            Err(_) => {
                return Err(TridentError::new(InvalidInputError::ReadInputFile {
                    path: path.display().to_string(),
                }));
            }
        };

        let mut config = Self {
            datastore: TRIDENT_DATASTORE_PATH_DEFAULT.into(),
        };
        for line in contents.lines() {
            if let Some(datastore_path) = line.strip_prefix("DatastorePath=") {
                config.datastore = datastore_path.trim().into();
            }
        }

        Ok(config)
    }

    /// Get the datastore path from the AgentConfig.
    pub fn datastore_path(&self) -> &Path {
        &self.datastore
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{fs, path::PathBuf};

    use tempfile::tempdir;
    use trident_api::error::ErrorKind;

    fn assert_read_error(path: &Path) {
        let error = AgentConfig::load_from_path(path)
            .err()
            .expect("reading this path should fail");
        assert_eq!(
            error.kind(),
            &ErrorKind::InvalidInput(InvalidInputError::ReadInputFile {
                path: path.display().to_string(),
            }),
        );
    }

    fn assert_default(path: &Path) {
        let config = AgentConfig::load_from_path(path).unwrap();
        assert_eq!(
            config.datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
    }

    #[test]
    fn missing_file_uses_default_datastore_path() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().join("missing.conf");

        assert_default(&path);
    }

    #[test]
    fn empty_and_unconfigured_files_use_default_datastore_path() {
        let temp_dir = tempdir().unwrap();
        let empty_path = temp_dir.path().join("empty.conf");
        let unconfigured_path = temp_dir.path().join("unconfigured.conf");
        fs::write(&empty_path, "").unwrap();
        fs::write(&unconfigured_path, "OtherSetting=value\n").unwrap();

        assert_default(&empty_path);
        assert_default(&unconfigured_path);
    }

    #[test]
    fn configured_datastore_path_is_trimmed() {
        let temp_dir = tempdir().unwrap();
        let path = temp_dir.path().join("trident.conf");
        fs::write(&path, "DatastorePath=  /special/datastore.sqlite  \n").unwrap();

        let config = AgentConfig::load_from_path(&path).unwrap();

        assert_eq!(
            config.datastore_path(),
            Path::new("/special/datastore.sqlite")
        );
    }

    #[test]
    fn directory_returns_read_error_with_supplied_path() {
        let temp_dir = tempdir().unwrap();

        assert_read_error(temp_dir.path());
    }

    #[test]
    fn invalid_utf8_after_setting_returns_read_error_with_noncanonical_path() {
        let temp_dir = tempdir().unwrap();
        let intermediate_dir = temp_dir.path().join("intermediate");
        fs::create_dir(&intermediate_dir).unwrap();

        let config_path = temp_dir.path().join("trident.conf");
        fs::write(&config_path, b"DatastorePath=/must/not/be/used\n\xff").unwrap();
        let supplied_path: PathBuf = intermediate_dir.join("../trident.conf");

        assert_read_error(&supplied_path);
        assert_eq!(
            supplied_path.display().to_string(),
            format!("{}/../trident.conf", intermediate_dir.display())
        );
    }
}
