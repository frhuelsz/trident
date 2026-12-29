// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! grub.cfg parsing and grub2-mkconfig execution.
//!
//! Used by the `update_default_grub` flow to extract boot args from the
//! generated grub.cfg and sync them back to /etc/default/grub.
//!
//! The parsing logic mirrors the Go implementation's `FindNonRecoveryLinuxLine`
//! and `ParseCommandLineArgs` from imagecustomizerlib/grubcfgutils.go.
//! The Go code uses a full grub tokenizer; this port uses simpler string-based
//! parsing that matches the behavior for grub2-mkconfig-generated output.

use std::fs;

use anyhow::{bail, Context, Error};
use log::{debug, info, trace};
use osutils::dependencies::Dependency;

use crate::constants::SYNC_ARG_NAMES;
use crate::OsModifierContext;

/// Possible grub.cfg locations, tried in order.
const GRUB_CFG_PATHS: &[&str] = &["/boot/grub2/grub.cfg", "/boot/grub/grub.cfg"];

/// Extract boot arguments from the generated grub.cfg.
///
/// Returns a tuple of (args_to_sync, optional_root_device).
/// `args_to_sync` contains entries like `["selinux=1", "rd.overlayfs=..."]`.
/// `root_device` is extracted separately because it maps to GRUB_DEVICE
/// rather than GRUB_CMDLINE_LINUX.
///
/// Mirrors Go `extractValuesFromGrubConfig` in modifydefaultgrub.go.
pub fn extract_boot_args_from_grub_cfg(
    ctx: &OsModifierContext,
) -> Result<(Vec<String>, Option<String>), Error> {
    let grub_cfg_path = find_grub_cfg(ctx)?;
    let content = fs::read_to_string(&grub_cfg_path)
        .with_context(|| format!("Failed to read '{}'", grub_cfg_path.display()))?;

    trace!("grub.cfg content:\n{content}");

    // Find the non-recovery linux command lines.
    // Go expects exactly one; error otherwise.
    let linux_lines = find_non_recovery_linux_lines(&content)?;
    if linux_lines.len() != 1 {
        bail!(
            "expected 1 non-recovery linux line, found {}",
            linux_lines.len()
        );
    }
    let linux_line = &linux_lines[0];
    debug!("Found linux line: {linux_line}");

    // Parse args from the linux line (skip first token which is the kernel path).
    let args_str = linux_line
        .split_whitespace()
        .skip(1) // skip kernel path (e.g., /boot/vmlinuz)
        .collect::<Vec<_>>();

    let mut values = Vec::new();
    let mut root_device = None;

    for token in &args_str {
        let (name, value) = match token.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (*token, None),
        };

        if SYNC_ARG_NAMES.contains(&name) {
            if let Some(v) = value {
                // Skip variable references (e.g., root=$rootdevice). Go's
                // ParseCommandLineArgs detects VAR_EXPANSION tokens and clears
                // the value; we match by skipping the token entirely.
                if v.starts_with('$') {
                    trace!("Skipping variable reference: {token}");
                    continue;
                }
                if name == "root" {
                    root_device = Some(v.to_string());
                } else {
                    values.push(format!("{name}={v}"));
                }
            }
        }
    }

    Ok((values, root_device))
}

/// Find the grub.cfg file on the filesystem.
fn find_grub_cfg(ctx: &OsModifierContext) -> Result<std::path::PathBuf, Error> {
    for path in GRUB_CFG_PATHS {
        let full = ctx.path(path);
        if full.exists() {
            return Ok(full);
        }
    }
    bail!("Could not find grub.cfg at any of: {:?}", GRUB_CFG_PATHS)
}

/// Return the first whitespace-delimited word from a line, or None if the
/// line is empty / whitespace-only.
fn first_word(line: &str) -> Option<&str> {
    line.split_whitespace().next()
}

/// Extract the quoted title from the text after the `menuentry` keyword.
/// Handles both single and double quotes. Returns the content between the
/// first pair of matching quotes, or None if no quoted string is found.
/// This mirrors Go's check of `line.Tokens[1].RawContent` — specifically
/// the title token, not the entire line.
fn extract_quoted_title(after_menuentry: &str) -> Option<&str> {
    let s = after_menuentry.trim();
    let quote = s.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let inner = &s[1..];
    let end = inner.find(quote)?;
    Some(&inner[..end])
}

/// Find the linux command lines from top-level, non-recovery menuentries.
///
/// Tracks generated GRUB block delimiters while ignoring quoted text, variable
/// expansions, escaped characters, and comments. Menuentries inside a submenu
/// or another block are ignored. Returns all eligible lines; the caller decides
/// whether exactly one is required. Returns an error when none are found.
fn find_non_recovery_linux_lines(content: &str) -> Result<Vec<String>, Error> {
    let mut brace_depth = 0usize;
    let mut top_level_menuentry: Option<bool> = None;
    let mut nested_menuentry_depths = Vec::new();
    let mut linux_lines = Vec::new();

    for line in content.lines() {
        if let Some(keyword) = first_word(line) {
            if keyword == "menuentry" {
                if brace_depth == 0 {
                    // The title, not class names or other header arguments,
                    // determines whether this root menuentry is a recovery entry.
                    let after_keyword = line.trim_start()["menuentry".len()..].trim();
                    let is_non_recovery = extract_quoted_title(after_keyword)
                        .is_none_or(|title| !title.contains("recovery"));
                    top_level_menuentry = Some(is_non_recovery);
                } else if top_level_menuentry.is_some() {
                    // A nested menuentry must not contribute linux lines to
                    // its containing top-level entry.
                    nested_menuentry_depths.push(brace_depth);
                }
            } else if keyword == "linux"
                && top_level_menuentry == Some(true)
                && nested_menuentry_depths.is_empty()
            {
                let after_linux = line.trim_start()["linux".len()..].trim();
                if !after_linux.is_empty() {
                    linux_lines.push(after_linux.to_string());
                }
            }
        }

        brace_depth = update_grub_brace_depth(line, brace_depth);
        while nested_menuentry_depths
            .last()
            .is_some_and(|depth| brace_depth <= *depth)
        {
            nested_menuentry_depths.pop();
        }
        if brace_depth == 0 {
            top_level_menuentry = None;
        }
    }

    if linux_lines.is_empty() {
        bail!("no linux line found in non-recovery menuentry");
    }

    Ok(linux_lines)
}

/// Update the block depth for one generated GRUB line.
///
/// Only standalone braces are block delimiters. Braces in quoted strings,
/// `${...}` expansions, escaped text, comments, and ordinary words are ignored.
fn update_grub_brace_depth(line: &str, mut depth: usize) -> usize {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    let mut quote = None;
    let mut expansion_depth = 0usize;

    while index < chars.len() {
        let current = chars[index];

        if current == '\\' {
            index += 2;
            continue;
        }

        if let Some(quote_char) = quote {
            if current == quote_char {
                quote = None;
            }
            index += 1;
            continue;
        }

        if expansion_depth > 0 {
            match current {
                '{' => expansion_depth += 1,
                '}' => expansion_depth -= 1,
                _ => {}
            }
            index += 1;
            continue;
        }

        if current == '\'' || current == '"' {
            quote = Some(current);
            index += 1;
            continue;
        }

        if current == '$' && chars.get(index + 1) == Some(&'{') {
            expansion_depth = 1;
            index += 2;
            continue;
        }

        if current == '#' && (index == 0 || chars[index - 1].is_whitespace()) {
            break;
        }

        let left_boundary = index == 0 || chars[index - 1].is_whitespace();
        let right_boundary = chars
            .get(index + 1)
            .is_none_or(|next| next.is_whitespace() || *next == ';');
        if left_boundary && right_boundary {
            match current {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }

        index += 1;
    }

    depth
}

/// Run grub2-mkconfig to regenerate the GRUB configuration.
pub fn run_grub_mkconfig(ctx: &OsModifierContext) -> Result<(), Error> {
    let grub_cfg_path = find_grub_cfg(ctx)?;

    info!("Running grub2-mkconfig -o '{}'", grub_cfg_path.display());

    Dependency::Grub2Mkconfig
        .cmd()
        .arg("-o")
        .arg(&grub_cfg_path)
        .run_and_check()
        .context("Failed to execute grub2-mkconfig")?;

    debug!("grub2-mkconfig completed successfully");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    // ---------------------------------------------------------------
    // Helper: write a grub.cfg in a temp dir and call the public API
    // ---------------------------------------------------------------
    fn extract_from_grub_cfg_str(content: &str) -> Result<(Vec<String>, Option<String>), Error> {
        let tmp = tempdir().unwrap();
        let grub_dir = tmp.path().join("boot/grub2");
        std::fs::create_dir_all(&grub_dir).unwrap();
        std::fs::write(grub_dir.join("grub.cfg"), content).unwrap();
        let ctx = OsModifierContext {
            root: tmp.path().to_path_buf(),
        };
        extract_boot_args_from_grub_cfg(&ctx)
    }

    // ======================= find_non_recovery_linux_lines =======================

    #[test]
    fn test_basic_non_recovery_with_recovery_entry() {
        let grub_cfg = indoc::indoc! {r#"
            set timeout=5
            menuentry 'Azure Linux' --class azurelinux {
                linux /boot/vmlinuz root=/dev/sda2 selinux=1 enforcing=1 rd.overlayfs=/a,/b,/c,/dev/sda3
                initrd /boot/initrd.img
            }
            menuentry 'Azure Linux (recovery)' --class azurelinux {
                linux /boot/vmlinuz root=/dev/sda2 single
                initrd /boot/initrd.img
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        let result = &lines[0];
        assert!(result.contains("root=/dev/sda2"));
        assert!(result.contains("selinux=1"));
        assert!(result.contains("rd.overlayfs="));
        assert!(!result.contains("single"));
    }

    #[test]
    fn test_single_non_recovery_entry() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("root=/dev/sda1"));
    }

    #[test]
    fn test_no_linux_line_errors() {
        let grub_cfg = "set timeout=5\n";
        assert!(find_non_recovery_linux_lines(grub_cfg).is_err());
    }

    #[test]
    fn test_only_recovery_entries_errors() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux (recovery)' {
                linux /boot/vmlinuz root=/dev/sda1 single
            }
        "#};
        assert!(find_non_recovery_linux_lines(grub_cfg).is_err());
    }

    #[test]
    fn test_recovery_detection_is_case_sensitive() {
        // Go uses case-sensitive "recovery" check.
        // "Recovery" (capital R) does NOT contain lowercase "recovery".
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux Recovery Mode' {
                linux /boot/vmlinuz root=/dev/sda1 single
            }
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda2
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(
            lines.len(),
            2,
            "uppercase 'Recovery' should not be filtered"
        );
    }

    #[test]
    fn test_multiple_non_recovery_entries() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux A' {
                linux /boot/vmlinuz root=/dev/sda1
            }
            menuentry 'Linux B' {
                linux /boot/vmlinuz root=/dev/sda2
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn test_reproduction_submenu_after_top_level_entry() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/root
            }
            submenu 'Advanced options' {
                menuentry 'Linux, older' {
                    linux /boot/vmlinuz-old root=/dev/old
                }
                menuentry 'Linux recovery' {
                    linux /boot/vmlinuz-recovery single
                }
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz root=/dev/root"]
        );
    }

    #[test]
    fn test_submenu_before_top_level_entry() {
        let grub_cfg = indoc::indoc! {r#"
            submenu 'Advanced options' {
                menuentry 'Linux, older' {
                    linux /boot/vmlinuz-old root=/dev/old
                }
            }
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/root
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz root=/dev/root"]
        );
    }

    #[test]
    fn test_only_submenu_entries_errors() {
        let grub_cfg = indoc::indoc! {r#"
            submenu 'Advanced options' {
                menuentry 'Linux' {
                    linux /boot/vmlinuz root=/dev/root
                }
            }
        "#};

        assert!(find_non_recovery_linux_lines(grub_cfg).is_err());
    }

    #[test]
    fn test_braces_in_quoted_menuentry_title() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Azure Linux {debug}' {
                linux /boot/vmlinuz root=/dev/root
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz root=/dev/root"]
        );
    }

    #[test]
    fn test_generated_expansions_and_comment_braces_do_not_change_depth() {
        let grub_cfg = indoc::indoc! {r#"
            set prefix=${root}/boot/{suffix}
            # unmatched opening {
            menuentry "Linux ${flavor} {" {
                set kernel="${prefix}/{vmlinuz}"
                linux ${kernel} root=${root} # trailing }
                function helper {
                    set value=${prefix}/{ignored}
                }
            } # unmatched opening {
            linux /boot/stray root=/dev/stray
            menuentry 'Linux after comments' {
                linux /boot/vmlinuz-next root=/dev/next
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec![
                "${kernel} root=${root} # trailing }",
                "/boot/vmlinuz-next root=/dev/next"
            ]
        );
    }

    #[test]
    fn test_escaped_quotes_and_ordinary_word_braces_are_not_delimiters() {
        let grub_cfg = indoc::indoc! {r#"
            set marker=word{brace
            set label="escaped quote: \" brace { still quoted"
            menuentry "Linux" {
                linux /boot/vmlinuz root=/dev/root
            }
            menuentry 'Linux after lexical text' {
                linux /boot/vmlinuz-next root=/dev/next
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec![
                "/boot/vmlinuz root=/dev/root",
                "/boot/vmlinuz-next root=/dev/next"
            ]
        );
    }

    #[test]
    fn test_linux_line_captures_full_args() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda2 selinux=1
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert!(lines[0].starts_with("/boot/vmlinuz"));
        assert!(lines[0].contains("selinux=1"));
    }

    #[test]
    fn test_tab_indented_grub_cfg() {
        // Real grub.cfg uses tabs, not spaces
        let grub_cfg = "menuentry 'Linux' {\n\tlinux /boot/vmlinuz root=/dev/sda2 selinux=1\n\tinitrd /boot/initrd.img\n}\n";

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("root=/dev/sda2"));
    }

    #[test]
    fn test_double_quoted_menuentry_title() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry "Azure Linux" {
                linux /boot/vmlinuz root=/dev/sda1
            }
            menuentry "Azure Linux (recovery)" {
                linux /boot/vmlinuz root=/dev/sda1 single
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains("single"));
    }

    #[test]
    fn test_recovery_in_class_not_in_title() {
        // "recovery" in --class flag should NOT filter the entry.
        // Go checks only the title token (Tokens[1].RawContent).
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Azure Linux' --class recovery-icon {
                linux /boot/vmlinuz root=/dev/sda1
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(
            lines.len(),
            1,
            "recovery in class name should not filter the entry"
        );
    }

    #[test]
    fn test_real_world_azl2_grub_cfg() {
        // Modeled after the AZL 2.0 grub.cfg which uses $variables
        let grub_cfg = indoc::indoc! {r#"
            set timeout=0
            set bootprefix=/boot
            search -n -u 33beac00-b378-4b0c-b0cb-d5dcebf2cf57 -s

            load_env -f $bootprefix/mariner.cfg

            set rootdevice=PARTUUID=c17c558b-068b-459c-92cb-f218d14b44a1

            menuentry "CBL-Mariner" {
            	linux $bootprefix/$mariner_linux       rd.auto=1 root=$rootdevice $mariner_cmdline lockdown=integrity selinux=0 $systemd_cmdline   $kernelopts
            	if [ -f $bootprefix/$mariner_initrd ]; then
            		initrd $bootprefix/$mariner_initrd
            	fi
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        // The linux line should capture the full args including $variables
        assert!(lines[0].contains("selinux=0"));
        assert!(lines[0].contains("root=$rootdevice"));
    }

    #[test]
    fn test_extract_skips_variable_references() {
        // root=$rootdevice should NOT produce a GRUB_DEVICE write
        let grub_cfg = indoc::indoc! {r#"
            menuentry "CBL-Mariner" {
            	linux /boot/vmlinuz root=$rootdevice selinux=0
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();
        assert_eq!(
            root_device, None,
            "Variable reference root=$rootdevice should be skipped"
        );
        assert!(
            args.contains(&"selinux=0".to_string()),
            "Non-variable args should still be captured"
        );
    }

    #[test]
    fn test_menuentry_without_linux_line() {
        // A menuentry that has no linux command — should not contribute a result
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Empty Entry' {
                set gfxpayload=keep
            }
            menuentry 'Real Entry' {
                linux /boot/vmlinuz root=/dev/sda1
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("root=/dev/sda1"));
    }

    #[test]
    fn test_linux_outside_menuentry_ignored() {
        // A "linux" keyword outside any top-level menuentry should be ignored.
        let grub_cfg = indoc::indoc! {r#"
            linux /boot/stray-vmlinuz root=/dev/stray
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1
            }
            linux /boot/stray-after-vmlinuz root=/dev/stray-after
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("root=/dev/sda1"));
    }

    #[test]
    fn test_nested_menuentry_and_stray_linux_lines_are_ignored() {
        let grub_cfg = indoc::indoc! {r#"
            linux /boot/before-vmlinuz root=/dev/before
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/root
                submenu 'Nested block' {
                    menuentry 'Nested Linux' {
                        linux /boot/nested-vmlinuz root=/dev/nested
                    }
                }
            }
            linux /boot/after-vmlinuz root=/dev/after
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz root=/dev/root"]
        );
    }

    #[test]
    fn test_multiple_linux_lines_in_one_entry_remain_an_exact_one_error() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/first
                linux /boot/vmlinuz root=/dev/second
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec![
                "/boot/vmlinuz root=/dev/first",
                "/boot/vmlinuz root=/dev/second"
            ]
        );
        let error = extract_from_grub_cfg_str(grub_cfg).unwrap_err();
        assert!(error.to_string().contains("expected 1"));
    }

    // ======================= extract_boot_args_from_grub_cfg =======================

    #[test]
    fn test_extract_args_basic() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Azure Linux' {
                linux /boot/vmlinuz root=/dev/sda2 selinux=1 enforcing=1 rd.overlayfs=/a,/b,/c,/dev/sda3
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();

        assert_eq!(root_device, Some("/dev/sda2".to_string()));
        assert!(args.contains(&"selinux=1".to_string()));
        assert!(args.contains(&"enforcing=1".to_string()));
        assert!(args.iter().any(|a| a.starts_with("rd.overlayfs=")));
        // root should NOT be in args (it goes to root_device)
        assert!(!args.iter().any(|a| a.starts_with("root=")));
    }

    #[test]
    fn test_extract_args_no_root() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz selinux=1
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();

        assert_eq!(root_device, None);
        assert!(args.contains(&"selinux=1".to_string()));
    }

    #[test]
    fn test_extract_args_ignores_unknown_args() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz quiet root=/dev/sda1 loglevel=3 selinux=1 splash
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();

        assert_eq!(root_device, Some("/dev/sda1".to_string()));
        assert_eq!(args, vec!["selinux=1"]);
        // quiet, loglevel, splash should NOT appear
    }

    #[test]
    fn test_extract_errors_on_multiple_non_recovery_entries() {
        // Go expects exactly 1 non-recovery linux line
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux A' {
                linux /boot/vmlinuz root=/dev/sda1
            }
            menuentry 'Linux B' {
                linux /boot/vmlinuz root=/dev/sda2
            }
        "#};

        let result = extract_from_grub_cfg_str(grub_cfg);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("expected 1"),
            "Error should mention expecting 1 line, got: {err_msg}"
        );
    }

    #[test]
    fn test_extract_args_with_roothash() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/mapper/root roothash=abc123 selinux=1 enforcing=1
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();

        assert_eq!(root_device, Some("/dev/mapper/root".to_string()));
        assert!(args.contains(&"roothash=abc123".to_string()));
        assert!(args.contains(&"selinux=1".to_string()));
        assert!(args.contains(&"enforcing=1".to_string()));
    }

    #[test]
    fn test_extract_args_empty_result() {
        // No sync-worthy args
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz quiet loglevel=3
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();
        assert!(args.is_empty());
        assert_eq!(root_device, None);
    }

    #[test]
    fn test_extract_missing_grub_cfg_errors() {
        let tmp = tempdir().unwrap();
        let ctx = OsModifierContext {
            root: tmp.path().to_path_buf(),
        };
        assert!(extract_boot_args_from_grub_cfg(&ctx).is_err());
    }

    #[test]
    fn test_extract_finds_grub2_path() {
        let tmp = tempdir().unwrap();
        let grub_dir = tmp.path().join("boot/grub2");
        std::fs::create_dir_all(&grub_dir).unwrap();
        std::fs::write(
            grub_dir.join("grub.cfg"),
            "menuentry 'L' {\n\tlinux /vmlinuz root=/dev/sda1\n}\n",
        )
        .unwrap();
        let ctx = OsModifierContext {
            root: tmp.path().to_path_buf(),
        };

        let (_, root) = extract_boot_args_from_grub_cfg(&ctx).unwrap();
        assert_eq!(root, Some("/dev/sda1".to_string()));
    }

    #[test]
    fn test_extract_finds_grub_fallback_path() {
        let tmp = tempdir().unwrap();
        // Only /boot/grub/ (not grub2/)
        let grub_dir = tmp.path().join("boot/grub");
        std::fs::create_dir_all(&grub_dir).unwrap();
        std::fs::write(
            grub_dir.join("grub.cfg"),
            "menuentry 'L' {\n\tlinux /vmlinuz root=/dev/sdb1\n}\n",
        )
        .unwrap();
        let ctx = OsModifierContext {
            root: tmp.path().to_path_buf(),
        };

        let (_, root) = extract_boot_args_from_grub_cfg(&ctx).unwrap();
        assert_eq!(root, Some("/dev/sdb1".to_string()));
    }
}
