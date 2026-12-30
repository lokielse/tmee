//! The MCP tab: what an agent is set up with, and the buttons that copy it.

use std::path::Path;
use std::time::Duration;

use gpui_kit::{Modifiers, TestAppContext, VisualTestContext};

use super::super::Tab;
use super::super::mcp::{COPIED_FOR, Snippet};
use super::window_at;
use crate::ai::test_support::FakeAi;
use crate::mcp_setup::{self, Program};

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
}

fn clipboard(cx: &mut VisualTestContext) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

#[gpui_kit::test]
fn what_an_agent_is_set_up_with_is_copied_with_a_click(cx: &mut TestAppContext) {
    let (_t, view, cx) = window_at(cx, FakeAi::default(), Tab::Mcp);
    // The Tmee that runs: here, the tests.
    let running = std::env::current_exe().unwrap();
    assert_eq!(view.read_with(cx, |v, _| v.program.clone()), Program { path: running.clone(), running: true });
    assert!(cx.debug_bounds("mcp-not-installed").is_none());
    let labels = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| (v.copied(), v.copy_label(Snippet::ClaudeCode), v.copy_label(Snippet::Json)));
    assert_eq!(labels(cx), (None, "Copy", "Copy"));
    assert_eq!(clipboard(cx), None);

    click("copy-claude-code", cx);
    assert_eq!(clipboard(cx), Some(mcp_setup::claude_code_command(&running)));
    assert_eq!(labels(cx), (Some(Snippet::ClaudeCode), "Copied", "Copy"));

    cx.executor().advance_clock(COPIED_FOR / 2);
    cx.run_until_parked();
    click("copy-mcp-json", cx);
    assert_eq!(clipboard(cx), Some(mcp_setup::json_config(&running)));
    assert_eq!(labels(cx), (Some(Snippet::Json), "Copy", "Copied"));

    // The moment of the first click has passed: the second one's goes on.
    cx.executor().advance_clock(COPIED_FOR / 2 + Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(labels(cx), (Some(Snippet::Json), "Copy", "Copied"));
    cx.executor().advance_clock(COPIED_FOR / 2);
    cx.run_until_parked();
    assert_eq!(labels(cx), (None, "Copy", "Copy"));
    assert_eq!(clipboard(cx), Some(mcp_setup::json_config(&running)), "what was copied stays");
}

#[gpui_kit::test]
fn a_tmee_that_runs_from_its_disk_image_sends_agents_to_the_applications_folder(cx: &mut TestAppContext) {
    let (_t, view, cx) = window_at(cx, FakeAi::default(), Tab::Mcp);
    view.update(cx, |v, cx| {
        v.program = mcp_setup::program(Some(Path::new("/Volumes/Tmee/Tmee.app/Contents/MacOS/Tmee")));
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mcp-not-installed").is_some(), "it says so");
    click("copy-claude-code", cx);
    assert_eq!(clipboard(cx).as_deref(), Some("claude mcp add --scope user tmee -- /Applications/Tmee.app/Contents/MacOS/Tmee mcp"));
    click("copy-mcp-json", cx);
    assert!(clipboard(cx).is_some_and(|json| json.contains("\"command\": \"/Applications/Tmee.app/Contents/MacOS/Tmee\"")));
}

#[gpui_kit::test]
fn the_instructions_have_a_tab_of_their_own(cx: &mut TestAppContext) {
    let (_t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    assert!(cx.debug_bounds("copy-claude-code").is_none());
    assert_eq!(Tab::ALL.map(Tab::title), ["General", "AI", "Templates", "MCP"]);
    view.update(cx, |v, cx| v.show(Tab::Mcp, cx));
    cx.run_until_parked();
    let (command, json) = (cx.debug_bounds("copy-claude-code").unwrap(), cx.debug_bounds("copy-mcp-json").unwrap());
    assert!(json.top() > command.bottom(), "Claude Code first");
}
