// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! grub.cfg parsing and grub2-mkconfig execution.
//!
//! Used by the `update_default_grub` flow to extract boot args from the
//! generated grub.cfg and sync them back to /etc/default/grub.
//!
//! The title matching and argument parsing mirror the Go implementation's
//! `FindNonRecoveryLinuxLine` and `ParseCommandLineArgs` from
//! imagecustomizerlib/grubcfgutils.go. This port uses simpler string-based
//! parsing with menuentry/submenu block tracking for grub2-mkconfig output.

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

/// Find the linux command lines from non-recovery menuentry blocks in grub.cfg.
///
/// Mirrors Go `FindNonRecoveryLinuxLine` in grubcfgutils.go:
/// - Iterates tokenized lines looking for `menuentry` keyword as first token.
/// - Checks the second token (title) for "recovery" (case-sensitive, matching Go).
/// - Collects `linux` lines from non-recovery menuentries.
/// - Returns all matches; caller decides whether to require exactly one.
///
/// Only top-level menuentries are considered. Structural braces on
/// menuentry/submenu headers and their closing braces determine block
/// boundaries; quoted text, comments, and braced variable expansions do not.
fn find_non_recovery_linux_lines(content: &str) -> Result<Vec<String>, Error> {
    #[derive(Clone, Copy)]
    enum BlockKind {
        Menuentry { non_recovery: bool },
        Submenu,
    }

    struct Block {
        kind: BlockKind,
        shell_depth: usize,
    }

    let mut blocks: Vec<Block> = Vec::new();
    let mut shell_braces = 0usize;
    let mut linux_lines = Vec::new();

    for line in content.lines() {
        let (braces, code_end) = structural_braces(line);
        let code = &line[..code_end];
        let keyword = match first_word(code) {
            Some(w) => w,
            None => continue,
        };

        let capture_linux = keyword == "linux"
            && matches!(
                blocks.as_slice(),
                [Block {
                    kind: BlockKind::Menuentry { non_recovery: true },
                    ..
                }]
            );
        let header_opening = if matches!(keyword, "menuentry" | "submenu") {
            braces.iter().find(|(_, brace)| *brace == '{').map(|b| b.0)
        } else {
            None
        };
        let trailing_closes = trailing_block_closes(code, &braces);
        let mut linux_end = code.len();

        for &(index, brace) in &braces {
            if Some(index) == header_opening {
                let kind = if keyword == "submenu" {
                    BlockKind::Submenu
                } else {
                    // Match recovery against the quoted title alone, as Go does.
                    let after_keyword = code.trim_start().strip_prefix(keyword).unwrap_or("");
                    let non_recovery = !extract_quoted_title(after_keyword)
                        .is_some_and(|title| title.contains("recovery"));
                    BlockKind::Menuentry { non_recovery }
                };
                blocks.push(Block {
                    kind,
                    shell_depth: shell_braces,
                });
            } else if brace == '{' && is_brace_token(code, index) {
                // Shell braces do not change GRUB nesting, but their matching
                // closes must not be mistaken for GRUB block boundaries.
                shell_braces += 1;
            } else if brace == '}' && is_brace_token(code, index) {
                let block_depth = blocks.last().map_or(0, |block| block.shell_depth);
                if shell_braces > block_depth {
                    shell_braces -= 1;
                    if trailing_closes.contains(&index) {
                        linux_end = linux_end.min(index);
                    }
                } else if trailing_closes.contains(&index) && blocks.pop().is_some() {
                    linux_end = linux_end.min(index);
                } else if blocks.is_empty() {
                    shell_braces = shell_braces.saturating_sub(1);
                }
            }
        }

        if capture_linux {
            let after_linux = code.trim_start().strip_prefix("linux").unwrap_or("");
            let linux_start = code.len() - after_linux.len();
            let after_linux = code.get(linux_start..linux_end).unwrap_or("").trim();
            if !after_linux.is_empty() {
                linux_lines.push(after_linux.to_string());
            }
        }
    }

    if linux_lines.is_empty() {
        bail!("no linux line found in non-recovery menuentry");
    }

    Ok(linux_lines)
}

/// Find structural brace positions and the end of code before any comment.
/// Braces in quoted text and `${...}` expansions are ignored. An unquoted
/// `#` starts a comment only at a token boundary, not in the middle of a word.
fn structural_braces(line: &str) -> (Vec<(usize, char)>, usize) {
    let mut chars = line.char_indices().peekable();
    let mut quote = None;
    let mut braces = Vec::new();

    while let Some((index, ch)) = chars.next() {
        if let Some(delimiter) = quote {
            if ch == '\\' {
                chars.next();
            } else if ch == delimiter {
                quote = None;
            }
            continue;
        }

        match ch {
            '\\' => {
                chars.next();
            }
            '\'' | '"' => quote = Some(ch),
            '$' if chars.peek().is_some_and(|(_, next)| *next == '{') => {
                chars.next();
                for (_, expansion_char) in chars.by_ref() {
                    if expansion_char == '}' {
                        break;
                    }
                }
            }
            '#' if index == 0
                || line[..index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace) =>
            {
                return (braces, index);
            }
            '{' | '}' => braces.push((index, ch)),
            _ => {}
        }
    }

    (braces, line.len())
}

/// Shell grouping braces are standalone tokens, not characters in words.
fn is_brace_token(code: &str, index: usize) -> bool {
    let is_boundary = |ch: char| ch.is_whitespace() || matches!(ch, '{' | '}' | ';');
    code[..index].chars().next_back().is_none_or(is_boundary)
        && code[index + 1..].chars().next().is_none_or(is_boundary)
}

/// Return the byte positions of a trailing run of structural block closers.
/// The caller distinguishes shell-group closes from GRUB block closes.
fn trailing_block_closes(code: &str, braces: &[(usize, char)]) -> Vec<usize> {
    let last_non_whitespace = code.trim_end().len();
    if last_non_whitespace == 0 {
        return Vec::new();
    }

    let mut closers = Vec::new();
    let mut suffix_start = last_non_whitespace;
    for (index, brace) in braces.iter().rev() {
        if *brace != '}' || !code[index + 1..suffix_start].trim().is_empty() {
            break;
        }
        closers.push(*index);
        suffix_start = *index;
    }

    closers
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
        let error = find_non_recovery_linux_lines(grub_cfg).unwrap_err();
        assert_eq!(
            error.to_string(),
            "no linux line found in non-recovery menuentry"
        );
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
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("root=/dev/sda1"));
    }

    #[test]
    fn test_submenu_before_top_level_entry_is_ignored() {
        let grub_cfg = indoc::indoc! {r#"
            submenu 'Older kernels' {
                menuentry 'Old Linux' {
                    linux /boot/vmlinuz-old root=/dev/old
                }
            }
            menuentry 'Current Linux' {
                linux /boot/vmlinuz root=/dev/current
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/current"]);
    }

    #[test]
    fn test_submenu_after_top_level_entry_is_ignored() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Current Linux' {
                linux /boot/vmlinuz root=/dev/current
            }
            submenu 'Advanced options' {
                menuentry 'Old Linux' {
                    linux /boot/vmlinuz-old root=/dev/old
                }
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/current"]);
    }

    #[test]
    fn test_multiple_kernels_and_recovery_entry_keep_one_top_level_match() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/current
            }
            menuentry 'Linux (recovery)' {
                linux /boot/vmlinuz root=/dev/current single
            }
            submenu 'Advanced options' {
                menuentry 'Linux, with old kernel' {
                    linux /boot/vmlinuz-old root=/dev/old
                }
            }
        "#};

        let (args, root_device) = extract_from_grub_cfg_str(grub_cfg).unwrap();
        assert_eq!(root_device, Some("/dev/current".to_string()));
        assert!(!args.iter().any(|arg| arg == "root=/dev/current"));
    }

    #[test]
    fn test_multiple_top_level_linux_lines_remain_multiple_helper_matches() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux A' {
                linux /boot/vmlinuz-a root=/dev/a
            }
            menuentry 'Linux B' {
                linux /boot/vmlinuz-b root=/dev/b
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("vmlinuz-a"));
        assert!(lines[1].contains("vmlinuz-b"));

        let error = extract_from_grub_cfg_str(grub_cfg).unwrap_err();
        assert!(error
            .to_string()
            .contains("expected 1 non-recovery linux line, found 2"));
    }

    #[test]
    fn test_closing_braces_do_not_require_matching_indentation() {
        let grub_cfg = indoc::indoc! {r#"
        menuentry 'Linux' {
            linux /boot/vmlinuz root=/dev/sda1
      }
            linux /boot/stray-vmlinuz root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_inline_closing_brace_with_comment_is_not_captured_as_linux_argument() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1 } # close menuentry
            linux /boot/stray-vmlinuz root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_hash_inside_linux_argument_is_preserved_but_comment_is_not() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=LABEL=foo#bar quiet # kernel note
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=LABEL=foo#bar quiet"]);
    }

    #[test]
    fn test_closing_brace_after_ordinary_command_closes_menuentry() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1
                set value=true } # close after ordinary command
            linux /boot/stray-vmlinuz root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_arbitrary_shell_brace_pairs_do_not_close_menuentry() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                echo shell-brace {
                    echo nested {
                    }
                }
                echo inline { text }
                linux /boot/vmlinuz root=/dev/sda1
            }
            linux /boot/stray root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_shell_groups_and_menuentry_closers_are_matched_independently() {
        let grub_cfg = indoc::indoc! {r#"
            function wrapper {
                menuentry 'Linux' {
                    echo shell-brace {
                        linux /boot/vmlinuz root=/dev/sda1
                    echo close } }
                linux /boot/stray root=/dev/stray
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_shell_brace_characters_in_words_and_escapes_are_not_groups() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                echo word{ word} \{ \}
                linux /boot/vmlinuz root=/dev/sda1 token=value}
            }
            linux /boot/stray root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1 token=value}"]);
    }

    #[test]
    fn test_inline_shell_and_menuentry_closers_are_not_linux_arguments() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                echo shell-brace {
                    linux /boot/vmlinuz root=/dev/sda1 } }
            linux /boot/stray root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_same_line_empty_menuentry_closure_does_not_leak_block_state() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Empty' {} # closed on header line
            linux /boot/stray-vmlinuz root=/dev/stray
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_submenu_only_config_has_no_non_recovery_linux_line() {
        let grub_cfg = indoc::indoc! {r#"
            linux /boot/stray-vmlinuz root=/dev/stray
            submenu 'Advanced options' {
                menuentry 'Old Linux' {
                    linux /boot/vmlinuz-old root=/dev/old
                }
            }
        "#};

        let error = extract_from_grub_cfg_str(grub_cfg).unwrap_err();
        assert!(error
            .to_string()
            .contains("no linux line found in non-recovery menuentry"));
    }

    #[test]
    fn test_linux_after_closed_menuentry_is_ignored() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux' {
                linux /boot/vmlinuz root=/dev/sda1
            }
            linux /boot/stray-vmlinuz root=/dev/stray
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_braces_in_titles_do_not_change_block_or_recovery_matching() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Linux {stable}' {
                linux /boot/vmlinuz root=/dev/sda1
            }
            menuentry "Linux } recovery {" {
                linux /boot/vmlinuz-recovery root=/dev/sda2 single
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(lines, vec!["/boot/vmlinuz root=/dev/sda1"]);
    }

    #[test]
    fn test_nested_submenus_and_variable_expansions_do_not_add_block_nesting() {
        let grub_cfg = indoc::indoc! {r#"
            menuentry 'Current Linux' --class ${menu_class} {
                if [ -f $bootprefix/$config ]; then
                    {
                        set nested_shell_block=true
                    }
                fi
                linux /boot/vmlinuz root=${rootvariable} root=$rootdevice
            }
            submenu 'Advanced options' {
                submenu 'Previous versions' {
                    menuentry 'Old Linux' {
                        linux /boot/vmlinuz-old root=/dev/old
                    }
                }
            }
        "#};

        let lines = find_non_recovery_linux_lines(grub_cfg).unwrap();
        assert_eq!(
            lines,
            vec!["/boot/vmlinuz root=${rootvariable} root=$rootdevice"]
        );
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
