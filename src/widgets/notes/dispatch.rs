// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::{board, store::Note};

const MAX_PROMPT_BYTES: usize = 48 * 1024;

#[derive(Clone)]
pub(super) struct Dispatch {
    pub agent: String,
    pub task: String,
    pub prompt: String,
}

impl Dispatch {
    pub fn build(agent: &str, note: &Note, col: usize, row: usize, notes: &[Note]) -> Result<Self> {
        let agent = agent.trim();
        if agent.is_empty() || !agent.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            bail!("Set Notes agent to a Herdr agent kind, e.g. codex or claude");
        }
        let model = board::parse(&note.body);
        let column = model.columns.get(col).context("No selected column")?;
        let card = column.cards.get(row).context("No selected task")?;
        let mut prompt = format!(
            "Tackle this task from docket.\nBoard: {}\nColumn: {}\nTask: {}\n\nRelated Markdown notes follow. Ask before changing the board's task status.\n",
            note.display_name(), column.title, card.text
        );
        let mut links: VecDeque<_> = board::extract_links(&card.text).into();
        let mut seen = HashSet::new();
        let mut included = HashSet::new();
        while let Some(link) = links.pop_front() {
            let name = link
                .split('|')
                .next()
                .unwrap_or(&link)
                .split('#')
                .next()
                .unwrap_or("")
                .trim();
            let name = name.strip_suffix(".md").unwrap_or(name);
            if !seen.insert(name.to_string()) {
                continue;
            }
            if let Some(target) = notes
                .iter()
                .find(|n| n.id == name || n.display_name() == name)
            {
                if !included.insert(target.id.as_str()) {
                    continue;
                }
                prompt.push_str(&format!(
                    "\n--- Note: {}.md ---\n{}\n",
                    target.id, target.body
                ));
                links.extend(board::extract_links(&target.body));
            } else {
                prompt.push_str(&format!("\nMissing linked note: [[{link}]]\n"));
            }
            if prompt.len() > MAX_PROMPT_BYTES {
                bail!("Task and linked notes exceed the 48 KiB dispatch limit");
            }
        }
        if prompt.len() > MAX_PROMPT_BYTES {
            bail!("Task exceeds the 48 KiB dispatch limit");
        }
        Ok(Self {
            agent: agent.into(),
            task: card.text.clone(),
            prompt,
        })
    }

    pub async fn launch(&self, workspace: &str, cwd: &Path) -> Result<String> {
        self.launch_with(Path::new("herdr"), workspace, cwd).await
    }

    async fn launch_with(&self, executable: &Path, workspace: &str, cwd: &Path) -> Result<String> {
        let created = run(
            executable,
            &[
                "tab",
                "create",
                "--workspace",
                workspace,
                "--cwd",
                cwd.to_str().context("Working directory is not UTF-8")?,
                "--label",
                "docket task",
                "--no-focus",
            ],
        )
        .await?;
        let tab = created
            .pointer("/result/tab/tab_id")
            .and_then(Value::as_str)
            .context("Herdr did not return a tab ID")?;
        let pane = created
            .pointer("/result/root_pane/pane_id")
            .and_then(Value::as_str)
            .context("Herdr did not return a root pane ID")?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        super::store::new_id().hash(&mut hasher);
        let name = format!("docket-{:016x}", hasher.finish());
        let result = async {
            run(
                executable,
                &[
                    "agent",
                    "start",
                    &name,
                    "--kind",
                    &self.agent,
                    "--pane",
                    pane,
                ],
            )
            .await?;
            run(executable, &["agent", "prompt", &name, &self.prompt]).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        result.with_context(|| {
            format!("Dispatch stopped in Herdr tab {tab}; inspect it before retrying")
        })?;
        Ok(tab.to_string())
    }
}

async fn run(executable: &Path, args: &[&str]) -> Result<Value> {
    let output = tokio::time::timeout(
        Duration::from_secs(40),
        tokio::process::Command::new(executable)
            .args(args)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .context("Herdr timed out; inspect the workspace before retrying")?
    .context("Could not run herdr")?;
    if !output.status.success() {
        bail!(
            "herdr {}: {}",
            args[..2].join(" "),
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(400)
                .collect::<String>()
        );
    }
    serde_json::from_slice(&output.stdout).context("Invalid Herdr response")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, body: &str) -> Note {
        Note {
            id: id.into(),
            body: body.into(),
            modified: std::time::SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn prompt_follows_links_once_and_reports_missing_notes() {
        let board = note("Board", "Board\n<!-- board -->\n## Todo\n- [ ] Other task\n- [ ] Implement [[Spec.md#Details|plan]] [[Missing]]\n");
        let notes = vec![
            note("Spec", "Spec\nRequirements [[Design]]"),
            note("Design", "Design\nSketch [[Spec]]"),
        ];
        let dispatch = Dispatch::build("claude", &board, 0, 1, &notes).unwrap();
        assert_eq!(dispatch.agent, "claude");
        assert!(dispatch.prompt.contains("Column: Todo"));
        assert!(dispatch.prompt.contains("Task: Implement"));
        assert!(!dispatch.prompt.contains("Other task"));
        assert_eq!(dispatch.prompt.matches("--- Note: Spec.md ---").count(), 1);
        assert!(dispatch.prompt.contains("Sketch [[Spec]]"));
        assert!(dispatch.prompt.contains("Missing linked note: [[Missing]]"));
    }

    #[test]
    fn invalid_selection_agent_and_oversized_context_are_refused() {
        let board = note("Board", "Board\n<!-- board -->\n## Todo\n- [ ] [[Spec]]");
        assert!(Dispatch::build("codex", &board, 0, 1, &[]).is_err());
        assert!(Dispatch::build("codex; touch /tmp/bad", &board, 0, 0, &[]).is_err());
        assert!(Dispatch::build(
            "codex",
            &board,
            0,
            0,
            &[note("Spec", &"x".repeat(MAX_PROMPT_BYTES))]
        )
        .is_err());
    }

    #[cfg(unix)]
    struct TestDir(std::path::PathBuf);
    #[cfg(unix)]
    impl TestDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    #[cfg(unix)]
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    async fn fake_herdr(fail_start: bool) -> (TestDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir(
            std::env::temp_dir().join(format!("docket-dispatch-{}", super::super::store::new_id())),
        );
        std::fs::create_dir_all(dir.path()).unwrap();
        let path = dir.path().join("herdr");
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys, pathlib
args = sys.argv[1:]
with pathlib.Path(__file__).with_name('calls').open('a') as f:
    f.write(json.dumps(args) + '\n')
if args[:2] == ['tab', 'create']:
    print(json.dumps({{"result": {{"tab": {{"tab_id": "w7:t8"}}, "root_pane": {{"pane_id": "w7:p9"}}}}}}))
elif args[:2] == ['agent', 'start'] and {fail}:
    print('agent_not_ready', file=sys.stderr)
    sys.exit(1)
else:
    print('{{"result": {{}}}}')
"#,
            fail = if fail_start { "True" } else { "False" }
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        (dir, path)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_targets_created_pane_and_passes_prompt_as_one_argument() {
        let (dir, executable) = fake_herdr(false).await;
        let dispatch = Dispatch {
            agent: "codex".into(),
            task: "task".into(),
            prompt: "Do it\n$(touch /tmp/nope) 'quotes'".into(),
        };
        assert_eq!(
            dispatch
                .launch_with(&executable, "w7", dir.path())
                .await
                .unwrap(),
            "w7:t8"
        );
        let calls: Vec<Vec<String>> = std::fs::read_to_string(dir.path().join("calls"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(calls.len(), 3);
        assert_eq!(&calls[0][..4], ["tab", "create", "--workspace", "w7"]);
        assert_eq!(calls[0].last().unwrap(), "--no-focus");
        assert_eq!(&calls[1][3..], ["--kind", "codex", "--pane", "w7:p9"]);
        assert_eq!(calls[1][2], calls[2][2]);
        assert_eq!(calls[2][3], dispatch.prompt);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_start_keeps_tab_reference_and_does_not_prompt() {
        let (dir, executable) = fake_herdr(true).await;
        let dispatch = Dispatch {
            agent: "claude".into(),
            task: "task".into(),
            prompt: "prompt".into(),
        };
        let error = dispatch
            .launch_with(&executable, "w7", dir.path())
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("w7:t8"));
        assert!(format!("{error:#}").contains("agent_not_ready"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("calls"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }
}
