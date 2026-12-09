//! Renders `task.dispatch.context` (IDE file, selection, diagnostics, branch)
//! into the agent's first user message.

use subvisor_protocol::rpc::DispatchContext;

/// Largest `<ide-context>` block, in chars.
pub const MAX_BLOCK_CHARS: usize = 200_000;
const TRUNCATED: &str = "… (truncated)";

/// The first user message: `prompt`, then (when `ctx` carries anything) a
/// blank line and an `<ide-context>` block. Values are inserted verbatim.
pub fn render_first_message(prompt: &str, ctx: Option<&DispatchContext>) -> String {
    let Some(ctx) = ctx else {
        return prompt.to_string();
    };
    if ctx.file.is_none()
        && ctx.branch.is_none()
        && ctx.selection.is_none()
        && ctx.diagnostics.is_empty()
    {
        return prompt.to_string();
    }
    format!("{prompt}\n\n{}", render_block(ctx))
}

fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.max(2) + 1)
}

/// `sel`: the selection text to show; `ndiag`: how many diagnostics to show;
/// `diag_cut`: whether to add the truncation marker after them.
fn render(ctx: &DispatchContext, sel: Option<&str>, ndiag: usize, diag_cut: bool) -> String {
    let mut out = String::from("<ide-context>\n");
    if let Some(f) = &ctx.file {
        out.push_str(&format!("File: {f}\n"));
    }
    if let Some(b) = &ctx.branch {
        out.push_str(&format!("Branch: {b}\n"));
    }
    if let (Some(s), Some(text)) = (&ctx.selection, sel) {
        let fence = fence_for(text);
        out.push_str(&format!(
            "Selection (lines {}-{}):\n{fence}\n{text}\n{fence}\n",
            s.start_line, s.end_line
        ));
    }
    if !ctx.diagnostics.is_empty() {
        out.push_str("Diagnostics:\n");
        for d in ctx.diagnostics.iter().take(ndiag) {
            out.push_str(&format!(
                "- {} line {}: {}\n",
                d.severity, d.line, d.message
            ));
        }
        if diag_cut {
            out.push_str(TRUNCATED);
            out.push('\n');
        }
    }
    out.push_str("</ide-context>");
    out
}

fn render_block(ctx: &DispatchContext) -> String {
    let full = render(
        ctx,
        ctx.selection.as_ref().map(|s| s.text.as_str()),
        ctx.diagnostics.len(),
        false,
    );
    if full.chars().count() <= MAX_BLOCK_CHARS {
        return full;
    }
    // Selection text first.
    let mut sel_text: Option<String> = None;
    if let Some(s) = &ctx.selection {
        let overhead = render(ctx, Some(TRUNCATED), ctx.diagnostics.len(), false)
            .chars()
            .count();
        // Fence escalation can add a few chars; reserve slack and re-check.
        let mut budget = MAX_BLOCK_CHARS.saturating_sub(overhead + 8);
        loop {
            let cut: String = s.text.chars().take(budget).collect();
            let t = format!("{cut}{TRUNCATED}");
            let r = render(ctx, Some(&t), ctx.diagnostics.len(), false);
            if r.chars().count() <= MAX_BLOCK_CHARS {
                return r;
            }
            if budget == 0 {
                sel_text = Some(TRUNCATED.to_string());
                break;
            }
            budget = budget.saturating_sub(r.chars().count() - MAX_BLOCK_CHARS);
            if budget == 0 {
                sel_text = Some(TRUNCATED.to_string());
                break;
            }
        }
    }
    // Then diagnostics, dropping from the end.
    let sel = sel_text.as_deref();
    for n in (0..ctx.diagnostics.len()).rev() {
        let r = render(ctx, sel, n, true);
        if r.chars().count() <= MAX_BLOCK_CHARS {
            return r;
        }
    }
    render(ctx, sel, 0, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use subvisor_protocol::rpc::{Diagnostic, Selection};

    fn empty() -> DispatchContext {
        DispatchContext {
            file: None,
            selection: None,
            diagnostics: vec![],
            branch: None,
        }
    }

    fn diag(sev: &str, line: u32, msg: &str) -> Diagnostic {
        Diagnostic {
            severity: sev.into(),
            line,
            message: msg.into(),
        }
    }

    #[test]
    fn none_and_empty_leave_prompt_unchanged() {
        assert_eq!(render_first_message("fix it", None), "fix it");
        assert_eq!(render_first_message("fix it", Some(&empty())), "fix it");
    }

    #[test]
    fn full_context_exact() {
        let ctx = DispatchContext {
            file: Some("app/src/Main.kt".into()),
            branch: Some("feature/x".into()),
            selection: Some(Selection {
                start_line: 3,
                end_line: 5,
                text: "val a = 1\nval b = 2".into(),
            }),
            diagnostics: vec![
                diag("error", 4, "Unresolved reference: c"),
                diag("warning", 9, "Unused"),
            ],
        };
        assert_eq!(
            render_first_message("fix it", Some(&ctx)),
            "fix it\n\n<ide-context>\nFile: app/src/Main.kt\nBranch: feature/x\n\
Selection (lines 3-5):\n```\nval a = 1\nval b = 2\n```\n\
Diagnostics:\n- error line 4: Unresolved reference: c\n- warning line 9: Unused\n</ide-context>"
        );
    }

    #[test]
    fn omits_absent_sections() {
        let ctx = DispatchContext {
            branch: Some("main".into()),
            ..empty()
        };
        assert_eq!(
            render_first_message("p", Some(&ctx)),
            "p\n\n<ide-context>\nBranch: main\n</ide-context>"
        );
    }

    #[test]
    fn fence_escalates_past_embedded_backticks() {
        let ctx = DispatchContext {
            selection: Some(Selection {
                start_line: 1,
                end_line: 1,
                text: "a ```` b ``` c".into(),
            }),
            ..empty()
        };
        let out = render_first_message("p", Some(&ctx));
        assert!(
            out.contains("lines 1-1):\n`````\na ```` b ``` c\n`````\n"),
            "{out}"
        );
    }

    #[test]
    fn truncates_selection_first() {
        let ctx = DispatchContext {
            selection: Some(Selection {
                start_line: 1,
                end_line: 2,
                text: "x".repeat(MAX_BLOCK_CHARS * 2),
            }),
            diagnostics: vec![diag("error", 1, "boom")],
            ..empty()
        };
        let out = render_first_message("p", Some(&ctx));
        let block = out.strip_prefix("p\n\n").unwrap();
        assert!(block.chars().count() <= MAX_BLOCK_CHARS);
        assert!(block.contains("x… (truncated)\n```\n"), "tail");
        assert!(block.contains("- error line 1: boom\n"));
        assert!(block.ends_with("</ide-context>"));
    }

    #[test]
    fn truncates_diagnostics_when_selection_cannot_absorb_it() {
        let ctx = DispatchContext {
            diagnostics: (0..10)
                .map(|i| diag("error", i, &"m".repeat(60_000)))
                .collect(),
            ..empty()
        };
        let out = render_first_message("p", Some(&ctx));
        let block = out.strip_prefix("p\n\n").unwrap();
        assert!(block.chars().count() <= MAX_BLOCK_CHARS);
        assert!(block.contains("\n… (truncated)\n</ide-context>"));
        assert!(block.contains("- error line 0: "));
        assert!(!block.contains("- error line 9: "));
    }
}
