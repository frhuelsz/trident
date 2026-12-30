use super::AgentConfig;

fn config_with_uuid_validation(value: Option<&str>) -> anyhow::Result<AgentConfig> {
    let vars = value
        .map(|value| {
            vec![(
                "TRIDENT_ACL_AGENT_KUBERNETES_VALIDATE_NODE_UUID".to_string(),
                value.to_string(),
            )]
        })
        .unwrap_or_default();

    AgentConfig::from_vars(vars)
}

#[test]
fn validate_node_uuid_defaults_false() {
    assert!(!config_with_uuid_validation(None)
        .expect("default config should parse")
        .kubernetes
        .validate_node_uuid);
}

#[test]
fn validate_node_uuid_empty_defaults_false() {
    assert!(!config_with_uuid_validation(Some(""))
        .expect("empty value should use the default")
        .kubernetes
        .validate_node_uuid);
}

#[test]
fn validate_node_uuid_true() {
    assert!(config_with_uuid_validation(Some("true"))
        .expect("true should enable validation")
        .kubernetes
        .validate_node_uuid);
}

#[test]
fn validate_node_uuid_false() {
    assert!(!config_with_uuid_validation(Some("false"))
        .expect("false should disable validation")
        .kubernetes
        .validate_node_uuid);
}

#[test]
fn validate_node_uuid_rejects_invalid_value() {
    let err = config_with_uuid_validation(Some("yes"))
        .expect_err("yes is not a valid boolean");

    assert!(format!("{err:#}").contains("yes"), "{err:#}");
}

#[test]
fn startup_summary_includes_validate_node_uuid() {
    let config =
        config_with_uuid_validation(Some("true")).expect("true should enable validation");
    let summary = format!("{:?}", config.redacted_for_logging());

    assert!(
        summary.contains("kubernetes.validate_node_uuid: true"),
        "{summary}"
    );
}
