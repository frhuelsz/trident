use std::{
    io::ErrorKind as IoErrorKind,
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
        let mut config = Self {
            datastore: TRIDENT_DATASTORE_PATH_DEFAULT.into(),
        };

        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == IoErrorKind::NotFound => {
                // Only absence selects defaults; other read failures need user attention.
                debug!(
                    "Agent configuration file not found at {}, using defaults",
                    path.display()
                );
                return Ok(config);
            }
            Err(error) => {
                return Err(error).structured(InvalidInputError::ReadInputFile {
                    path: path.display().to_string(),
                })?;
            }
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

    use trident_api::error::ErrorKind;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn missing_empty_and_unconfigured_files_use_default() {
        let temp_dir = tempfile::tempdir().unwrap();
        let missing = temp_dir.path().join("missing.conf");
        let empty = temp_dir.path().join("empty.conf");
        let unconfigured = temp_dir.path().join("unconfigured.conf");
        fs::write(&empty, "").unwrap();
        fs::write(&unconfigured, "OtherSetting=value\n").unwrap();

        assert_eq!(
            AgentConfig::load_from_path(missing)
                .unwrap()
                .datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
        assert_eq!(
            AgentConfig::load_from_path(empty).unwrap().datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
        assert_eq!(
            AgentConfig::load_from_path(unconfigured)
                .unwrap()
                .datastore_path(),
            Path::new(TRIDENT_DATASTORE_PATH_DEFAULT)
        );
    }

    #[test]
    fn read_failure_preserves_supplied_path() {
        let temp_dir = tempfile::tempdir().unwrap();
        fs::create_dir(temp_dir.path().join("child")).unwrap();
        let supplied_path = temp_dir.path().join("child/..");
        let error = AgentConfig::load_from_path(&supplied_path).err().unwrap();
        let expected_path = supplied_path.display().to_string();

        assert!(matches!(
            error.kind(),
            ErrorKind::InvalidInput(InvalidInputError::ReadInputFile { path })
                if path == &expected_path
        ));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_file_returns_structured_read_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let supplied_path = temp_dir.path().join("unreadable.conf");
        fs::write(&supplied_path, "DatastorePath=/configured/path\n").unwrap();
        let expected_path = supplied_path.display().to_string();
        fs::set_permissions(&supplied_path, fs::Permissions::from_mode(0o0)).unwrap();

        match fs::read(&supplied_path) {
            Ok(_) => {
                eprintln!(
                    "skipping permission assertion: this environment bypasses file mode bits"
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                eprintln!("permission denial enforced; checking structured read error");
                let error = AgentConfig::load_from_path(&supplied_path)
                    .err()
                    .expect("unreadable config must return an error");

                assert!(matches!(
                    error.kind(),
                    ErrorKind::InvalidInput(InvalidInputError::ReadInputFile { path })
                        if path == &expected_path
                ));
            }
            Err(error) => panic!("could not probe unreadable file: {error}"),
        }
    }

    #[test]
    fn invalid_utf8_after_datastore_line_is_a_read_error() {
        let temp_dir = tempfile::tempdir().unwrap();
        let supplied_path = temp_dir.path().join("invalid-utf8.conf");
        fs::write(&supplied_path, b"DatastorePath=/valid/path\n\xff").unwrap();
        let error = AgentConfig::load_from_path(&supplied_path).err().unwrap();
        let expected_path = supplied_path.display().to_string();

        assert!(matches!(
            error.kind(),
            ErrorKind::InvalidInput(InvalidInputError::ReadInputFile { path })
                if path == &expected_path
        ));
    }

    #[test]
    fn trims_datastore_path_and_uses_last_matching_line() {
        let temp_dir = tempfile::tempdir().unwrap();
        let path = temp_dir.path().join("agent.conf");
        fs::write(
            &path,
            "DatastorePath= /first/path \nDatastorePath=  /last/path  \n",
        )
        .unwrap();

        assert_eq!(
            AgentConfig::load_from_path(path).unwrap().datastore_path(),
            Path::new("/last/path")
        );
    }
}
