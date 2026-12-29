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

/// Find the linux command lines from top-level, non-recovery menuentry blocks.
///
/// Brace depth is tracked outside quoted text so menuentries nested in
/// submenus are ignored and lines after a menuentry closes are not collected.
/// Recovery filtering remains a case-sensitive check of the quoted title.
/// Returns all matching lines; the caller decides whether to require exactly one.
fn find_non_recovery_linux_lines(content: &str) -> Result<Vec<String>, Error> {
    let mut brace_depth = 0usize;
    let mut in_top_level_menuentry = false;
    let mut linux_lines = Vec::new();

    for line in content.lines() {
        if let Some(keyword) = first_word(line) {
            if keyword == "menuentry" && brace_depth == 0 {
                // Only menuentries outside any existing block are eligible.
                // The second token is the quoted title; keep recovery
                // detection scoped to it, as in Go.
                let after_keyword =
                    line[line.find("menuentry").unwrap() + "menuentry".len()..].trim();
                in_top_level_menuentry = extract_quoted_title(after_keyword)
                    .is_none_or(|title| !title.contains("recovery"));
            } else if in_top_level_menuentry && keyword == "linux" {
                // Capture everything after the "linux" keyword.
                let after_linux = line[line.find("linux").unwrap() + "linux".len()..].trim();
                if !after_linux.is_empty() {
                    linux_lines.push(after_linux.to_string());
                }
            }
        }

        let depth_delta = brace_delta_outside_quotes(line);
        if depth_delta >= 0 {
            brace_depth += depth_delta as usize;
        } else {
            brace_depth = brace_depth.saturating_sub(depth_delta.unsigned_abs() as usize);
        }
        if brace_depth == 0 {
            in_top_level_menuentry = false;
        }
    }

    if linux_lines.is_empty() {
        bail!("no linux line found in non-recovery menuentry");
    }

    Ok(linux_lines)
}

/// Count opening and closing braces outside single- or double-quoted text.
fn brace_delta_outside_quotes(line: &str) -> i32 {
    let mut depth_delta = 0i32;
    let mut quote = None;
    let mut escaped = false;

    for ch in line.chars() {
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active_quote {
                quote = None;
            }
        } else {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '{' => depth_delta += 1,
                '}' => depth_delta -= 1,
                _ => {}
            }
        }
    }

    depth_delta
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
        // A "linux" keyword outside any menuentry should be ignored
        let grub_cfg = indoc::indoc! {r#"
            linux /boot/stray-vmlinuz root=/dev/stray
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        // The stray line comes before any menuentry block and is ignored.
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("root=/dev/sda1"));
    }

    #[test]
    fn test_submenu_entries_are_ignored_after_top_level_entry() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Azure Linux' --class azurelinux {
                linux /boot/vmlinuz-6.6.60 root=UUID=abc selinux=1
                initrd /boot/initramfs-6.6.60.img
            }
            submenu 'Advanced options for Azure Linux' --class azurelinux {
                menuentry 'Azure Linux, with Linux 6.6.60' {
                    linux /boot/vmlinuz-6.6.60 root=UUID=abc selinux=1
                }
                menuentry 'Azure Linux, with Linux 6.6.60 (recovery mode)' {
                    linux /boot/vmlinuz-6.6.60 root=UUID=abc single
                }
                menuentry 'Azure Linux, with Linux 6.6.51' {
                    linux /boot/vmlinuz-6.6.51 root=UUID=abc selinux=1
                }
                menuentry 'Azure Linux, with Linux 6.6.51 (recovery mode)' {
                    linux /boot/vmlinuz-6.6.51 root=UUID=abc single
                }
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz-6.6.60 root=UUID=abc selinux=1"]
        );
    }

    #[test]
    fn test_submenu_before_top_level_entry_is_ignored() {
        let grub_cfg = indoc::indoc! {r#"
            submenu 'Advanced options' {
                menuentry 'Linux 6.6.51' {
                    linux /boot/vmlinuz-6.6.51 root=/dev/submenu
                }
            }
            menuentry 'Linux' {
                linux /boot/vmlinuz-6.6.60 root=/dev/top
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz-6.6.60 root=/dev/top"]
        );
    }

    #[test]
    fn test_only_submenu_entries_return_error() {
        let grub_cfg = indoc::indoc! {r#"
            submenu 'Advanced options' {
                menuentry 'Linux 6.6.60' {
                    linux /boot/vmlinuz root=/dev/sda1
                }
            }
        "#};

        assert!(find_non_recovery_linux_lines(grub_cfg).is_err());
    }

    #[test]
    fn test_braces_in_title_do_not_change_top_level_block_tracking() {
        // The unmatched closing brace must not cancel the menuentry's opening
        // brace; otherwise its linux line and the following submenu are scoped
        // incorrectly.
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Azure Linux }debug' {
                linux /boot/vmlinuz root=/dev/top
            }
            submenu 'Advanced options' {
                menuentry 'Nested Linux' {
                    linux /boot/vmlinuz root=/dev/nested
                }
            }
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz root=/dev/top"]
        );
    }

    #[test]
    fn test_linux_after_closed_menuentry_is_ignored() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/entry
            }
            linux /boot/stray root=/dev/stray
        "#};

        assert_eq!(
            find_non_recovery_linux_lines(grub_cfg).unwrap(),
            vec!["/boot/vmlinuz root=/dev/entry"]
        );
    }

    #[test]
    fn test_only_stray_and_nested_linux_lines_return_error() {
        let grub_cfg = indoc::indoc! {r#"
            linux /boot/stray root=/dev/stray
            submenu 'Advanced options' {
                menuentry 'Nested Linux' {
                    linux /boot/vmlinuz root=/dev/nested
                }
            }
        "#};

        assert!(find_non_recovery_linux_lines(grub_cfg).is_err());
    }

    #[test]
    fn test_extract_uses_top_level_entry_with_multiple_submenu_kernels() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Azure Linux' {
                linux /boot/vmlinuz-6.6.60 root=UUID=abc selinux=1 enforcing=1
            }
            submenu 'Advanced options' {
                menuentry 'Linux 6.6.60' {
                    linux /boot/vmlinuz-6.6.60 root=UUID=abc single
                }
                menuentry 'Linux 6.6.51' {
                    linux /boot/vmlinuz-6.6.51 root=UUID=other selinux=0
                }
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();
        assert_eq!(root_device.as_deref(), Some("UUID=abc"));
        assert!(args.contains(&"selinux=1".to_string()));
        assert!(args.contains(&"enforcing=1".to_string()));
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
