//! `${…}` interpolation of axis values and parameters into scalar strings.
//!
//! `meta/docs/2026-06-22-image-definitions.md` §8: `params` are a convenience for interpolating axis values into
//! scalars and naming a derived constant. There is exactly one construct — `${name}` substitution
//! into a string — and it only ever produces values, never structure. A name resolves to a matrix
//! axis value or to another parameter (which may itself interpolate, resolved here with cycle
//! detection).

use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde_yaml_ng::Value;

use crate::error::ConfigError;

const OPEN: &str = "${";
const CLOSE: char = '}';

/// Interpolation names under this namespace are **deferred**: `interpolate` leaves `${inputs.<name>}`
/// verbatim (rather than erroring on an undefined var) so a later workspace-aware pass can resolve
/// them to producer artifact paths (`meta/docs/2026-09-09-inter-image-dependencies.md` §2.1).
const DEFERRED_NAMESPACE: &str = "inputs.";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ResolvedValue {
    text: String,
    reserved_slug_ranges: Vec<(usize, usize)>,
}

/// A flat lookup of every interpolation name: matrix axis values plus fully-resolved parameters.
#[derive(Debug, Clone)]
pub(crate) struct Context {
    values: BTreeMap<String, ResolvedValue>,
}

impl Context {
    pub(crate) fn get(&self, name: &str) -> Option<&ResolvedValue> {
        self.values.get(name)
    }
}

/// Opaque provenance for reserved `${slug}` occurrences in an interpolated YAML tree.
#[derive(Debug, Clone, Default)]
pub struct SlugProvenance {
    strings: BTreeMap<Vec<ProvenanceKey>, Vec<(usize, usize)>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ProvenanceKey {
    Map(String),
    Sequence(usize),
}

fn mapping_key(key: &Value) -> String {
    match key {
        Value::String(text) => format!("string:{text}"),
        other => format!(
            "yaml:{}",
            serde_yaml_ng::to_string(other).unwrap_or_else(|_| format!("{other:?}"))
        ),
    }
}

impl SlugProvenance {
    pub(crate) fn record(&mut self, path: &[ProvenanceKey], ranges: Vec<(usize, usize)>) {
        if !ranges.is_empty() {
            self.strings.insert(path.to_vec(), ranges);
        }
    }
}

/// Replace only `${slug}` occurrences recorded as reserved interpolation syntax.
pub fn finalize_slug(value: &Value, provenance: &SlugProvenance, slug: &str) -> Value {
    fn walk(
        value: &Value,
        provenance: &SlugProvenance,
        slug: &str,
        path: &mut Vec<ProvenanceKey>,
    ) -> Value {
        match value {
            Value::String(text) => {
                let mut result = text.clone();
                if let Some(ranges) = provenance.strings.get(path) {
                    for &(start, end) in ranges.iter().rev() {
                        if result.get(start..end) == Some("${slug}") {
                            result.replace_range(start..end, slug);
                        }
                    }
                }
                Value::String(result)
            }
            Value::Sequence(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    path.push(ProvenanceKey::Sequence(index));
                    out.push(walk(item, provenance, slug, path));
                    path.pop();
                }
                Value::Sequence(out)
            }
            Value::Mapping(map) => {
                let mut out = serde_yaml_ng::Mapping::new();
                for (key, item) in map {
                    path.push(ProvenanceKey::Map(mapping_key(key)));
                    out.insert(key.clone(), walk(item, provenance, slug, path));
                    path.pop();
                }
                Value::Mapping(out)
            }
            other => other.clone(),
        }
    }

    walk(value, provenance, slug, &mut Vec::new())
}

/// Resolve `params` (raw strings that may reference axes or other params) against the cell's `axes`,
/// returning a context usable to interpolate the merged config tree.
pub(crate) fn build_context(
    axes: &BTreeMap<String, String>,
    params: &IndexMap<String, String>,
) -> Result<Context, ConfigError> {
    let mut resolved = Context {
        values: axes
            .iter()
            .map(|(name, value)| {
                (
                    name.clone(),
                    ResolvedValue {
                        text: value.clone(),
                        reserved_slug_ranges: Vec::new(),
                    },
                )
            })
            .collect(),
    };
    resolved.values.insert(
        "slug".to_owned(),
        ResolvedValue {
            text: "${slug}".to_owned(),
            reserved_slug_ranges: vec![(0, 7)],
        },
    );
    let mut stack = Vec::new();
    for name in params.keys() {
        resolve_param(name, params, &mut resolved.values, &mut stack)?;
    }
    Ok(resolved)
}

/// Interpolate every `${…}` occurrence in every string scalar of `value`, in place.
pub(crate) fn interpolate_tree_with_provenance(
    value: &mut Value,
    context: &Context,
    provenance: &mut SlugProvenance,
) -> Result<(), ConfigError> {
    fn walk(
        value: &mut Value,
        context: &Context,
        provenance: &mut SlugProvenance,
        path: &mut Vec<ProvenanceKey>,
    ) -> Result<(), ConfigError> {
        match value {
            Value::String(text) if text.contains(OPEN) => {
                let (replacement, ranges) =
                    interpolate_parts(text, &mut |name| context.get(name).cloned())?;
                *text = replacement;
                provenance.record(path, ranges);
            }
            Value::Sequence(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    path.push(ProvenanceKey::Sequence(index));
                    walk(item, context, provenance, path)?;
                    path.pop();
                }
            }
            Value::Mapping(map) => {
                for (key, item) in map.iter_mut() {
                    path.push(ProvenanceKey::Map(mapping_key(key)));
                    walk(item, context, provenance, path)?;
                    path.pop();
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(value, context, provenance, &mut Vec::new())
}

pub(crate) fn interpolate_base_tree(
    value: &mut Value,
    context: &Context,
) -> Result<(), ConfigError> {
    match value {
        Value::String(text) if text.contains(OPEN) => {
            *text = interpolate_strict(text, &mut |name| context.get(name).cloned())?;
        }
        Value::Sequence(items) => {
            for item in items.iter_mut() {
                interpolate_base_tree(item, context)?;
            }
        }
        Value::Mapping(map) => {
            for (_key, item) in map.iter_mut() {
                interpolate_base_tree(item, context)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn resolve_param(
    name: &str,
    params: &IndexMap<String, String>,
    resolved: &mut BTreeMap<String, ResolvedValue>,
    stack: &mut Vec<String>,
) -> Result<(), ConfigError> {
    if resolved.contains_key(name) || !params.contains_key(name) {
        return Ok(());
    }
    if stack.iter().any(|seen| seen == name) {
        stack.push(name.to_owned());
        return Err(ConfigError::ParamCycle {
            chain: stack.join(" → "),
        });
    }
    let raw = params.get(name).cloned().unwrap_or_default();
    stack.push(name.to_owned());
    for referenced in references(&raw) {
        resolve_param(&referenced, params, resolved, stack)?;
    }
    let (value, ranges) = interpolate_parts(&raw, &mut |lookup| resolved.get(lookup).cloned())?;
    stack.pop();
    resolved.insert(
        name.to_owned(),
        ResolvedValue {
            text: value,
            reserved_slug_ranges: ranges,
        },
    );
    Ok(())
}

/// Replace every `${name}` in `input`, resolving each name through `lookup`. An unresolved name is a
/// hard error; an unterminated `${` is rejected (it would silently swallow the rest of the string).
fn interpolate_parts(
    input: &str,
    lookup: &mut impl FnMut(&str) -> Option<ResolvedValue>,
) -> Result<(String, Vec<(usize, usize)>), ConfigError> {
    let mut out = String::with_capacity(input.len());
    let mut ranges = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else {
            return Err(ConfigError::UnterminatedInterpolation {
                text: input.to_owned(),
            });
        };
        let name = &after[..end];
        match lookup(name) {
            Some(value) => {
                let base = out.len();
                out.push_str(&value.text);
                for (sub_start, sub_end) in value.reserved_slug_ranges {
                    ranges.push((base + sub_start, base + sub_end));
                }
            }
            None if name.starts_with(DEFERRED_NAMESPACE) => {
                out.push_str(OPEN);
                out.push_str(name);
                out.push(CLOSE);
            }
            None => {
                return Err(ConfigError::UndefinedVar {
                    name: name.to_owned(),
                    at: input.to_owned(),
                });
            }
        }
        rest = &after[end + CLOSE.len_utf8()..];
    }
    out.push_str(rest);
    Ok((out, ranges))
}

fn interpolate_strict(
    input: &str,
    lookup: &mut impl FnMut(&str) -> Option<ResolvedValue>,
) -> Result<String, ConfigError> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else {
            return Err(ConfigError::UnterminatedInterpolation {
                text: input.to_owned(),
            });
        };
        let name = &after[..end];
        if name == "slug" {
            return Err(ConfigError::UndefinedVar {
                name: "slug".to_owned(),
                at: input.to_owned(),
            });
        }
        match lookup(name) {
            Some(value) if !value.reserved_slug_ranges.is_empty() => {
                return Err(ConfigError::UndefinedVar {
                    name: "slug".to_owned(),
                    at: input.to_owned(),
                });
            }
            Some(value) => out.push_str(&value.text),
            None if name.starts_with(DEFERRED_NAMESPACE) => {
                out.push_str(OPEN);
                out.push_str(name);
                out.push(CLOSE);
            }
            None => {
                return Err(ConfigError::UndefinedVar {
                    name: name.to_owned(),
                    at: input.to_owned(),
                });
            }
        }
        rest = &after[end + CLOSE.len_utf8()..];
    }
    out.push_str(rest);
    Ok(out)
}

fn references(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else { break };
        out.push(after[..end].to_owned());
        rest = &after[end + CLOSE.len_utf8()..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axes(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn params(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn resolves_axis_value() {
        let ctx = build_context(&axes(&[("arch", "amd64")]), &params(&[])).unwrap();
        assert_eq!(ctx.get("arch").map(|v| v.text.as_str()), Some("amd64"));
    }

    #[test]
    fn resolves_param_referencing_another_param() {
        let ctx = build_context(
            &axes(&[]),
            &params(&[("grubEfiPkg", "grub2-efi-${efiArch}"), ("efiArch", "x64")]),
        )
        .unwrap();
        assert_eq!(
            ctx.get("grubEfiPkg").map(|v| v.text.as_str()),
            Some("grub2-efi-x64")
        );
    }

    #[test]
    fn resolves_param_referencing_axes() {
        let ctx = build_context(
            &axes(&[("release", "3.0"), ("variant", "grub")]),
            &params(&[("osTag", "${release}-${variant}")]),
        )
        .unwrap();
        assert_eq!(ctx.get("osTag").map(|v| v.text.as_str()), Some("3.0-grub"));
    }

    #[test]
    fn defers_the_inputs_namespace() {
        // `${inputs.*}` must survive interpolation verbatim for the later resolution pass, rather
        // than erroring as an undefined var.
        let ctx = build_context(&axes(&[("arch", "amd64")]), &params(&[])).unwrap();
        let mut value: Value =
            serde_yaml_ng::from_str("source: \"${inputs.payload}\"\nplatform: linux/${arch}\n")
                .unwrap();
        let mut provenance = SlugProvenance::default();
        interpolate_tree_with_provenance(&mut value, &ctx, &mut provenance).unwrap();
        assert_eq!(value["source"].as_str(), Some("${inputs.payload}"));
        assert_eq!(value["platform"].as_str(), Some("linux/amd64"));
    }

    #[test]
    fn undefined_variable_is_an_error() {
        let err = build_context(&axes(&[]), &params(&[("p", "${missing}")])).unwrap_err();
        assert!(
            matches!(err, ConfigError::UndefinedVar { .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn parameter_cycle_is_detected() {
        let err = build_context(&axes(&[]), &params(&[("a", "${b}"), ("b", "${a}")])).unwrap_err();
        assert!(matches!(err, ConfigError::ParamCycle { .. }), "got {err:?}");
    }

    #[test]
    fn interpolates_a_value_tree() {
        let ctx = build_context(&axes(&[("arch", "amd64")]), &params(&[])).unwrap();
        let mut value: Value =
            serde_yaml_ng::from_str("platform: linux/${arch}\nplain: keep\n").unwrap();
        let mut provenance = SlugProvenance::default();
        interpolate_tree_with_provenance(&mut value, &ctx, &mut provenance).unwrap();
        assert_eq!(value["platform"].as_str(), Some("linux/amd64"));
        assert_eq!(value["plain"].as_str(), Some("keep"));
    }

    #[test]
    fn slug_placeholder_is_provenance_marked_and_axis_literals_are_not() {
        let ctx = build_context(
            &axes(&[("edition", "${slug}")]),
            &params(&[
                ("manifest", "../../artifacts/${slug}.spdx.json"),
                ("literal", "${edition}"),
            ]),
        )
        .unwrap();
        let mut config: Value = serde_yaml_ng::from_str(
            "reserved: ../../artifacts/${slug}.spdx.json\nthroughParam: ${manifest}\nliteralParam: ${literal}\n",
        )
        .unwrap();
        let mut provenance = SlugProvenance::default();
        interpolate_tree_with_provenance(&mut config, &ctx, &mut provenance).unwrap();
        assert_eq!(
            config["reserved"].as_str(),
            Some("../../artifacts/${slug}.spdx.json")
        );
        assert_eq!(
            config["throughParam"].as_str(),
            Some("../../artifacts/${slug}.spdx.json")
        );
        assert_eq!(config["literalParam"].as_str(), Some("${slug}"));

        let finalized = finalize_slug(&config, &provenance, "gadget_full_arm64_vhd");
        assert_eq!(
            finalized["reserved"].as_str(),
            Some("../../artifacts/gadget_full_arm64_vhd.spdx.json")
        );
        assert_eq!(
            finalized["throughParam"].as_str(),
            Some("../../artifacts/gadget_full_arm64_vhd.spdx.json")
        );
        assert_eq!(finalized["literalParam"].as_str(), Some("${slug}"));
    }

    #[test]
    fn strict_base_rejects_direct_and_param_slug_but_accepts_axis_literal() {
        let ctx = build_context(
            &axes(&[("edition", "${slug}")]),
            &params(&[("manifest", "${slug}"), ("alias", "${manifest}")]),
        )
        .unwrap();

        let mut direct: Value = serde_yaml_ng::from_str("path: ${slug}\n").unwrap();
        assert!(matches!(
            interpolate_base_tree(&mut direct, &ctx),
            Err(ConfigError::UndefinedVar { ref name, .. }) if name == "slug"
        ));

        let mut param: Value = serde_yaml_ng::from_str("path: ${manifest}\n").unwrap();
        assert!(matches!(
            interpolate_base_tree(&mut param, &ctx),
            Err(ConfigError::UndefinedVar { ref name, .. }) if name == "slug"
        ));

        let mut alias: Value = serde_yaml_ng::from_str("path: ${alias}\n").unwrap();
        assert!(matches!(
            interpolate_base_tree(&mut alias, &ctx),
            Err(ConfigError::UndefinedVar { ref name, .. }) if name == "slug"
        ));

        let mut literal: Value = serde_yaml_ng::from_str("path: ${edition}\n").unwrap();
        interpolate_base_tree(&mut literal, &ctx).unwrap();
        assert_eq!(literal["path"].as_str(), Some("${slug}"));
    }

    #[test]
    fn slug_placeholder_preserves_inputs_and_unused_errors() {
        let ctx = build_context(
            &axes(&[]),
            &params(&[("manifest", "${slug}/${inputs.payload}")]),
        )
        .unwrap();
        let mut value: Value = serde_yaml_ng::from_str("path: ${manifest}\n").unwrap();
        let mut provenance = SlugProvenance::default();
        interpolate_tree_with_provenance(&mut value, &ctx, &mut provenance).unwrap();
        assert_eq!(value["path"].as_str(), Some("${slug}/${inputs.payload}"));

        assert!(matches!(
            build_context(&axes(&[]), &params(&[("unused", "${missing}")])),
            Err(ConfigError::UndefinedVar { .. })
        ));
        assert!(matches!(
            build_context(&axes(&[]), &params(&[("a", "${b}"), ("b", "${a}")]),),
            Err(ConfigError::ParamCycle { .. })
        ));
    }

    #[test]
    fn interpolates_and_finalizes_below_non_string_mapping_keys() {
        let ctx = build_context(
            &axes(&[("arch", "amd64")]),
            &params(&[("manifest", "../../artifacts/${slug}.spdx.json")]),
        )
        .unwrap();
        let mut value: Value =
            serde_yaml_ng::from_str("? 1\n: platform/${arch}/${manifest}\n").unwrap();
        let mut provenance = SlugProvenance::default();
        interpolate_tree_with_provenance(&mut value, &ctx, &mut provenance).unwrap();
        let (key, item) = value.as_mapping().unwrap().iter().next().unwrap();
        assert_eq!(key.as_i64(), Some(1));
        assert_eq!(
            item.as_str(),
            Some("platform/amd64/../../artifacts/${slug}.spdx.json")
        );
        let finalized = finalize_slug(&value, &provenance, "gadget_full_arm64_vhd");
        let (_, finalized_item) = finalized.as_mapping().unwrap().iter().next().unwrap();
        assert_eq!(
            finalized_item.as_str(),
            Some("platform/amd64/../../artifacts/gadget_full_arm64_vhd.spdx.json")
        );
    }
}
