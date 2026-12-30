use super::{CosiEntries, CosiEntry};

trait RegistrationOutcome {
    fn succeeded(&self) -> bool;
    fn error_message(&self) -> Option<String>;
}

impl RegistrationOutcome for () {
    fn succeeded(&self) -> bool {
        true
    }

    fn error_message(&self) -> Option<String> {
        None
    }
}

impl RegistrationOutcome for Result<(), anyhow::Error> {
    fn succeeded(&self) -> bool {
        self.is_ok()
    }

    fn error_message(&self) -> Option<String> {
        self.as_ref().err().map(ToString::to_string)
    }
}

#[test]
fn test_cosi_entries_register_duplicate() {
    let mut entries = CosiEntries::default();
    let first = entries.register(
        "file.txt",
        CosiEntry {
            offset: 0,
            size: 100,
        },
    );
    assert!(first.succeeded());

    let offset_before_duplicate = entries.next_entry_offset();
    let duplicate = entries.register(
        "file.txt",
        CosiEntry {
            offset: 512,
            size: 200,
        },
    );
    assert!(!duplicate.succeeded(), "duplicate registration must fail");

    let message = duplicate.error_message().expect("duplicate error message");
    assert!(message.contains("Found multiple entries in COSI file with path"));
    assert!(message.contains("\"file.txt\""));
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.get("file.txt"),
        Some(&CosiEntry {
            offset: 0,
            size: 100
        })
    );
    assert_eq!(entries.next_entry_offset(), offset_before_duplicate);
}

#[test]
fn test_cosi_entries_from_iterator_duplicate_panics() {
    let entries = [
        (
            "file.txt".into(),
            CosiEntry {
                offset: 0,
                size: 100,
            },
        ),
        (
            "file.txt".into(),
            CosiEntry {
                offset: 512,
                size: 200,
            },
        ),
    ];

    assert!(
        std::panic::catch_unwind(|| entries.into_iter().collect::<CosiEntries>()).is_err(),
        "collecting duplicate paths must panic"
    );
}
