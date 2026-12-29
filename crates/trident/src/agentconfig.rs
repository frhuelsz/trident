use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use log::debug;

use trident_api::{
    constants::{AGENT_CONFIG_PATH, TRIDENT_DATASTORE_PATH_DEFAULT},
    error::{InvalidInputError, ReportError, TridentError},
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
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // If the config file does not exist, we proceed with defaults.
                // Only log this at debug level to avoid alarming users unnecessarily.
                debug!(
                    "Agent configuration file not found at {}, using defaults",
                    path.display()
                );
                return Ok(Self {
                    datastore: TRIDENT_DATASTORE_PATH_DEFAULT.into(),
                });
            }
            Err(error) => {
                return Err::<Self, _>(error).structured(InvalidInputError::ReadInputFile {
                    path: path.display().to_string(),
                });
            }
        };

        let mut config = Self {
            datastore: TRIDENT_DATASTORE_PATH_DEFAULT.into(),
        };

        for line in contents.lines() {
            if let Some(path) = line.strip_prefix("DatastorePath=") {
                config.datastore = path.trim().into();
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

    use std::fs;

    use trident_api::error::{ErrorKind, InvalidInputError};

    #[test]
    fn missing_configuration_uses_default_datastore_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("missing.conf");

        let config = AgentConfig::load_from_path(&config_path).unwrap();

        assert_eq!(
            config.datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
    }

    #[test]
    fn directory_configuration_path_preserves_supplied_path_in_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        fs::create_dir(temp_dir.path().join("nested")).unwrap();
        fs::create_dir(temp_dir.path().join("probe.conf")).unwrap();
        let config_path = temp_dir.path().join("nested/../probe.conf");
        assert!(config_path.display().to_string().contains("nested/../"));

        let error = AgentConfig::load_from_path(&config_path)
            .err()
            .expect("reading a directory as a file should fail");

        assert_eq!(
            error.kind(),
            &ErrorKind::InvalidInput(InvalidInputError::ReadInputFile {
                path: config_path.display().to_string(),
            })
        );
    }

    #[test]
    fn invalid_utf8_configuration_returns_structured_read_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let config_path = temp_dir.path().join("invalid-utf8.conf");
        fs::write(&config_path, b"DatastorePath=/valid/datastore\n\xff").unwrap();

        let error = AgentConfig::load_from_path(&config_path)
            .err()
            .expect("invalid UTF-8 should fail to read");

        assert_eq!(
            error.kind(),
            &ErrorKind::InvalidInput(InvalidInputError::ReadInputFile {
                path: config_path.display().to_string(),
            })
        );
    }

    #[test]
    fn readable_configuration_trims_datastore_path_and_defaults_when_absent() {
        let temp_dir = tempfile::tempdir().unwrap();
        let configured_path = temp_dir.path().join("configured.conf");
        let default_path = temp_dir.path().join("default.conf");
        fs::write(
            &configured_path,
            "DatastorePath=  /custom/datastore.sqlite  \n",
        )
        .unwrap();
        fs::write(&default_path, "OtherSetting=value\n").unwrap();

        let configured = AgentConfig::load_from_path(&configured_path).unwrap();
        let defaulted = AgentConfig::load_from_path(&default_path).unwrap();

        assert_eq!(
            configured.datastore_path(),
            Path::new("/custom/datastore.sqlite")
        );
        assert_eq!(
            defaulted.datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
    }
}
