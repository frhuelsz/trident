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
        let mut config = Self {
            datastore: TRIDENT_DATASTORE_PATH_DEFAULT.into(),
        };

        match fs::read_to_string(path) {
            Ok(contents) => {
                for line in contents.lines() {
                    if let Some(datastore_path) = line.strip_prefix("DatastorePath=") {
                        config.datastore = datastore_path.trim().into();
                    }
                }
            }
            Err(error) if error.kind() == IoErrorKind::NotFound => {
                // If the config file does not exist, we proceed with defaults.
                // Only log this at debug level to avoid alarming users unnecessarily.
                debug!(
                    "Agent configuration file not found at {}, using defaults",
                    path.display()
                );
            }
            Err(_) => {
                return Err(TridentError::new(InvalidInputError::ReadInputFile {
                    path: path.display().to_string(),
                }));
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

    use std::path::Path;

    use trident_api::{
        constants::TRIDENT_DATASTORE_PATH_DEFAULT,
        error::{ErrorKind, InvalidInputError},
    };

    #[test]
    fn load_from_path_trims_datastore_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("trident.conf");
        fs::write(&config_path, "DatastorePath=  /tmp/custom.sqlite  \n").unwrap();

        let config = AgentConfig::load_from_path(&config_path).unwrap();

        assert_eq!(config.datastore_path(), Path::new("/tmp/custom.sqlite"));
    }

    #[test]
    fn load_from_path_uses_default_without_datastore_setting() {
        let temp_dir = tempfile::tempdir().unwrap();

        for (name, contents) in [("empty.conf", ""), ("no-key.conf", "OtherSetting=value\n")] {
            let config_path = temp_dir.path().join(name);
            fs::write(&config_path, contents).unwrap();

            let config = AgentConfig::load_from_path(config_path).unwrap();

            assert_eq!(
                config.datastore_path(),
                Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
            );
        }
    }

    #[test]
    fn load_from_path_uses_default_when_file_is_missing() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("missing.conf");

        let config = AgentConfig::load_from_path(config_path).unwrap();

        assert_eq!(
            config.datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
    }

    #[test]
    fn load_from_path_reports_directory_with_original_noncanonical_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join(".");
        let expected_kind = ErrorKind::InvalidInput(InvalidInputError::ReadInputFile {
            path: config_path.display().to_string(),
        });

        let Err(error) = AgentConfig::load_from_path(&config_path) else {
            panic!("loading a directory should fail");
        };

        assert_eq!(error.kind(), &expected_kind);
        assert!(config_path.display().to_string().ends_with("/."));
    }

    #[test]
    fn load_from_path_rejects_invalid_utf8_after_valid_setting() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("invalid-utf8.conf");
        fs::write(&config_path, b"DatastorePath=/tmp/custom.sqlite\n\xff").unwrap();
        let expected_kind = ErrorKind::InvalidInput(InvalidInputError::ReadInputFile {
            path: config_path.display().to_string(),
        });

        let Err(error) = AgentConfig::load_from_path(&config_path) else {
            panic!("loading invalid UTF-8 should fail");
        };

        assert_eq!(error.kind(), &expected_kind);
    }
}
