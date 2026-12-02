// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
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
        worker_args(agent)?;
        let model = board::parse(&note.body);
        let column = model.columns.get(col).context("No selected column")?;
        let card = column.cards.get(row).context("No selected task")?;
        let mut prompt = format!(
            "Tackle this task from docket.\nBoard: {}\nColumn: {}\nTask: {}\n\nComplete the selected task using the related Markdown notes below. You are a docket worker in the current Herdr workspace. Work only in your private temporary directory. Do not change the board or source notes. Return a self-contained Markdown result describing the work, findings, and any limitations. Docket will save your final response in its notes and close this worker automatically. If a necessary action is denied, explain it in the result rather than waiting for user input.\n",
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

    pub async fn launch(&self, workspace: &str, notes_dir: &Path) -> Result<PathBuf> {
        self.launch_with(
            Path::new("herdr"),
            &std::env::current_exe()?,
            workspace,
            notes_dir,
        )
        .await
    }

    async fn launch_with(
        &self,
        executable: &Path,
        docket: &Path,
        workspace: &str,
        notes_dir: &Path,
    ) -> Result<PathBuf> {
        worker_args(&self.agent)?;
        let work = WorkDir::create()?;
        let notes_dir =
            std::fs::canonicalize(notes_dir).context("Resolve docket notes directory")?;
        let result_id = format!("Agent result {}", super::store::new_id());
        let result_path = notes_dir.join(format!("{result_id}.md"));
        let prompt = format!("{}\nResult destination: {}\nReturn your final response; docket writes this file for you.\n", self.prompt, result_path.display());
        if prompt.len() > MAX_PROMPT_BYTES {
            bail!("Task and linked notes exceed the 48 KiB dispatch limit");
        }
        let created = run_json(
            executable,
            &[
                "tab",
                "create",
                "--workspace",
                workspace,
                "--cwd",
                work.0
                    .to_str()
                    .context("Temporary directory is not UTF-8")?,
                "--label",
                "docket worker",
                "--no-focus",
            ],
        )
        .await?;
        let tab = created
            .pointer("/result/tab/tab_id")
            .and_then(Value::as_str)
            .context("Herdr did not return a tab ID")?;
        let setup = async {
            let pane = created
                .pointer("/result/root_pane/pane_id")
                .and_then(Value::as_str)
                .context("Herdr did not return a root pane ID")?;
            let job = Job {
                agent: self.agent.clone(),
                task: self.task.clone(),
                prompt,
                notes_dir,
                result_id,
                tab: tab.into(),
            };
            let job_path = work.0.join("job.json");
            std::fs::write(&job_path, serde_json::to_vec(&job)?)?;
            let command = format!(
                "{} notes-worker {}",
                shell_quote(docket)?,
                shell_quote(&job_path)?
            );
            run(executable, &["pane", "run", pane, &command]).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = setup {
            // A rejected/uncertain submission may still have queued work; keep its files.
            let retained = work.keep();
            return Err(error).with_context(|| {
                format!(
                    "Dispatch stopped in Herdr tab {tab}; inspect it before retrying (files: {})",
                    retained.display()
                )
            });
        }
        work.keep();
        tokio::time::timeout(Duration::from_secs(WORKER_TIMEOUT + 120), async {
            loop {
                if result_path.is_file() {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .with_context(|| format!("Worker did not save a result; inspect Herdr tab {tab}"))?;
        Ok(result_path)
    }
}

const WORKER_TIMEOUT: u64 = 3600;
const MAX_RESULT_BYTES: u64 = 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct Job {
    agent: String,
    task: String,
    prompt: String,
    notes_dir: PathBuf,
    result_id: String,
    tab: String,
}

struct WorkDir(PathBuf);

impl WorkDir {
    fn create() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("docket-worker-{}", super::store::new_id()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }

    fn keep(mut self) -> PathBuf {
        std::mem::take(&mut self.0)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn shell_quote(path: &Path) -> Result<String> {
    let path = path.to_str().context("Worker path is not UTF-8")?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

fn worker_args(agent: &str) -> Result<Vec<&'static str>> {
    match agent {
        "codex" => Ok(vec![
            "exec",
            "--sandbox",
            "workspace-write",
            "-c",
            "approval_policy=\"never\"",
            "--skip-git-repo-check",
            "--ephemeral",
            "--output-last-message",
            "reply.md",
            "-",
        ]),
        "claude" => Ok(vec![
            "--print",
            "--permission-mode",
            "acceptEdits",
            "--permission-prompts",
            "none",
            "--output-format",
            "json",
            "--no-session-persistence",
        ]),
        _ => bail!("Notes dispatch supports codex or claude; set Notes agent to one of these"),
    }
}

fn read_bounded(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_RESULT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RESULT_BYTES {
        bail!("Worker output exceeds 1 MiB; see {}", path.display());
    }
    String::from_utf8(bytes).context("Worker output is not UTF-8")
}

async fn execute(job: &Job, dir: &Path, executable: &Path) -> Result<String> {
    let prompt = dir.join("prompt.md");
    std::fs::write(&prompt, &job.prompt)?;
    let status = tokio::time::timeout(
        Duration::from_secs(WORKER_TIMEOUT),
        tokio::process::Command::new(executable)
            .args(worker_args(&job.agent)?)
            .current_dir(dir)
            .stdin(std::fs::File::open(prompt)?)
            .stdout(std::fs::File::create(dir.join("stdout"))?)
            .stderr(std::fs::File::create(dir.join("stderr"))?)
            .kill_on_drop(true)
            .status(),
    )
    .await
    .context("Worker exceeded the one-hour time limit")??;
    if !status.success() {
        bail!(
            "Worker exited with {status}: {}",
            read_bounded(&dir.join("stderr"))?
        );
    }
    let reply = if job.agent == "codex" {
        read_bounded(&dir.join("reply.md"))?
    } else {
        let response: Value = serde_json::from_str(&read_bounded(&dir.join("stdout"))?)?;
        if response.get("is_error").and_then(Value::as_bool) == Some(true) {
            bail!("Claude failed: {response}");
        }
        response
            .get("result")
            .and_then(Value::as_str)
            .context("Claude returned no result")?
            .into()
    };
    if reply.trim().is_empty() {
        bail!("Worker returned an empty result");
    }
    Ok(reply)
}

pub(crate) async fn run_worker(job_path: &Path) -> Result<()> {
    run_worker_with(job_path, None, Path::new("herdr")).await
}

async fn run_worker_with(job_path: &Path, agent: Option<&Path>, herdr: &Path) -> Result<()> {
    let job: Job = serde_json::from_slice(&std::fs::read(job_path)?)?;
    if agent.is_none() && std::env::var("HERDR_TAB_ID").as_deref() != Ok(job.tab.as_str()) {
        bail!("Worker must run in its own Herdr tab {}", job.tab);
    }
    let dir = job_path
        .parent()
        .context("Worker job has no parent directory")?;
    let outcome = execute(&job, dir, agent.unwrap_or_else(|| Path::new(&job.agent))).await;
    let (label, text) = match &outcome {
        Ok(reply) => ("Completed", reply.clone()),
        Err(error) => (
            "Failed",
            format!("{error:#}\n\nWorker files retained at {}", dir.display()),
        ),
    };
    let mut note = Note {
        id: job.result_id.clone(),
        body: format!(
            "{}\n\nTask: {}\nAgent: {}\nStatus: {label}\n\n{text}\n",
            job.result_id, job.task, job.agent
        ),
        modified: std::time::SystemTime::now(),
    };
    // Preserve the job and logs if saving fails, so a response is never silently lost.
    super::store::save(&job.notes_dir, "main", &mut note).with_context(|| {
        format!(
            "Could not save result; worker files remain at {}",
            dir.display()
        )
    })?;
    if outcome.is_ok() {
        std::fs::remove_dir_all(dir)?;
    }
    if let Err(error) = run(herdr, &["tab", "close", &job.tab]).await {
        note.body.push_str(&format!(
            "\nCould not close worker tab {}: {error:#}\n",
            job.tab
        ));
        super::store::save(&job.notes_dir, "main", &mut note)?;
    }
    outcome.map(|_| ())
}

async fn run(executable: &Path, args: &[&str]) -> Result<()> {
    run_output(executable, args).await.map(|_| ())
}

async fn run_json(executable: &Path, args: &[&str]) -> Result<Value> {
    let output = run_output(executable, args).await?;
    serde_json::from_slice(&output).context("Invalid Herdr response")
}

async fn run_output(executable: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = tokio::time::timeout(
        Duration::from_secs(40),
        tokio::process::Command::new(executable)
            .args(args)
            .current_dir(std::env::temp_dir())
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
    Ok(output.stdout)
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
    fn recursive_context_deduplicates_cycles_and_aliases_by_note_id() {
        let board = note(
            "Board",
            "Board\n<!-- board -->\n## Todo\n- [ ] [[Spec]] [[Specification.md#details|alias]]",
        );
        let notes = vec![
            note("Spec", "Specification\nRequirements [[Design]] [[Spec]]"),
            note("Design", "Design\n[[Spec.md#heading]] [[Other]]"),
            note("Other", "Other\n[[Design]]"),
        ];
        let built = Dispatch::build("codex", &board, 0, 0, &notes).unwrap();
        for id in ["Spec", "Design", "Other"] {
            assert_eq!(
                built
                    .prompt
                    .matches(&format!("--- Note: {id}.md ---"))
                    .count(),
                1
            );
        }
        assert!(!built.prompt.contains("Missing linked note"));
        assert!(built
            .prompt
            .contains("Docket will save your final response"));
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
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(path.with_extension("py"), body).unwrap();
        // Execute an unchanged file: parallel spawns can inherit a fixture's write
        // descriptor until exec, making newly written executables fail with ETXTBSY.
        if !path.exists() {
            std::os::unix::fs::symlink(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dispatch-script.py"),
                &path,
            )
            .unwrap();
        }
        path
    }

    fn job(notes_dir: &Path, agent: &str) -> Job {
        Job {
            agent: agent.into(),
            task: "Implement [[Spec]]".into(),
            prompt: "Task with 'quotes' and $(touch /tmp/never-run-this)\nSecond line".into(),
            notes_dir: notes_dir.into(),
            result_id: "Agent result test".into(),
            tab: "w7:t8".into(),
        }
    }

    #[test]
    fn permissions_and_unsupported_agents_are_explicit() {
        let args = worker_args("codex").unwrap();
        assert!(args.contains(&"workspace-write"));
        assert!(args.contains(&"approval_policy=\"never\""));
        assert!(!args.iter().any(|arg| arg.contains("bypass")));
        assert!(worker_args("claude").unwrap().contains(&"acceptEdits"));
        assert!(worker_args("unsupported").is_err());
        let work = WorkDir::create().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&work.0).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worker_delivers_exact_stdin_saves_reply_and_cleans_before_closing() {
        let fixture = WorkDir::create().unwrap();
        let work = WorkDir::create().unwrap();
        let job = job(&fixture.0, "codex");
        let job_path = work.0.join("job.json");
        std::fs::write(&job_path, serde_json::to_vec(&job).unwrap()).unwrap();
        let agent = script(
            &fixture.0,
            "agent",
            r#"import json, pathlib, sys
root = pathlib.Path(__file__).parent
(root / 'received').write_text(sys.stdin.read())
(root / 'cwd').write_text(str(pathlib.Path.cwd()))
(root / 'args').write_text(json.dumps(sys.argv[1:]))
pathlib.Path('reply.md').write_text('A useful result\n\nAll requirements checked.')
"#,
        );
        let herdr = script(
            &fixture.0,
            "herdr",
            &format!(
                r#"import pathlib, json, sys
root = pathlib.Path(__file__).parent
assert (root / 'Agent result test.md').is_file()
assert not pathlib.Path({work:?}).exists()
assert sys.argv[1:] == ['tab', 'close', 'w7:t8']
(root / 'closed').touch()
"#,
                work = work.0.to_str().unwrap()
            ),
        );
        run_worker_with(&job_path, Some(&agent), &herdr)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(fixture.0.join("received")).unwrap(),
            job.prompt
        );
        assert_eq!(
            std::fs::read_to_string(fixture.0.join("cwd")).unwrap(),
            work.0.to_str().unwrap()
        );
        assert!(fixture.0.join("closed").exists());
        let saved = std::fs::read_to_string(fixture.0.join("Agent result test.md")).unwrap();
        assert!(saved.contains("A useful result"));
        assert!(saved.contains("Status: Completed"));
        assert!(!saved.contains("Could not close worker tab"));
        assert!(saved.contains(&job.task));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failure_is_saved_with_diagnostics_and_closes_only_its_tab() {
        let fixture = WorkDir::create().unwrap();
        let work = WorkDir::create().unwrap();
        let job = job(&fixture.0, "claude");
        let path = work.0.join("job.json");
        std::fs::write(&path, serde_json::to_vec(&job).unwrap()).unwrap();
        let agent = script(
            &fixture.0,
            "agent",
            "import sys\nprint('permission denied', file=sys.stderr)\nsys.exit(1)",
        );
        let herdr = script(
            &fixture.0,
            "herdr",
            "import sys\nassert sys.argv[1:] == ['tab', 'close', 'w7:t8']\nprint('{}')",
        );
        assert!(run_worker_with(&path, Some(&agent), &herdr).await.is_err());
        let saved = std::fs::read_to_string(fixture.0.join("Agent result test.md")).unwrap();
        assert!(saved.contains("Status: Failed"));
        assert!(saved.contains("permission denied"), "{saved}");
        assert!(saved.contains(work.0.to_str().unwrap()));
        assert!(work.0.join("stderr").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_json_errors_empty_replies_and_oversized_results_are_refused() {
        let fixture = WorkDir::create().unwrap();
        let work = WorkDir::create().unwrap();
        for (response, valid) in [
            (r#"{"result":"Final answer","is_error":false}"#, true),
            (r#"{"result":"Denied","is_error":true}"#, false),
            (r#"{"result":""}"#, false),
            (r#"{}"#, false),
        ] {
            let agent = script(&fixture.0, "agent", &format!("print({response:?})"));
            let result = execute(&job(&fixture.0, "claude"), &work.0, &agent).await;
            assert_eq!(result.is_ok(), valid, "response {response}: {result:?}");
        }
        let path = work.0.join("huge");
        std::fs::write(&path, vec![b'x'; MAX_RESULT_BYTES as usize + 1]).unwrap();
        assert!(read_bounded(&path).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn launch_creates_workspace_worker_and_keeps_context_out_of_shell_command() {
        let fixture = WorkDir::create().unwrap();
        let herdr = script(
            &fixture.0,
            "herdr",
            r#"import json, pathlib, shlex, sys
root = pathlib.Path(__file__).parent
args = sys.argv[1:]
with (root / 'calls').open('a') as f: f.write(json.dumps(args) + '\n')
if args[:2] == ['tab', 'create']:
    assert args[2:4] == ['--workspace', 'w7']
    assert args[-1] == '--no-focus'
    cwd = pathlib.Path(args[args.index('--cwd') + 1])
    assert cwd != root and cwd.is_dir()
    print('{"result":{"tab":{"tab_id":"w7:t8"},"root_pane":{"pane_id":"w7:p9"}}}')
else:
    assert args[:3] == ['pane', 'run', 'w7:p9']
    command = shlex.split(args[3])
    assert command[0] == "/tmp/docket with 'quotes'"
    assert command[1] == 'notes-worker'
    path = pathlib.Path(command[2])
    job = json.loads(path.read_text())
    assert '$(touch' in job['prompt']
    assert job['tab'] == 'w7:t8'
    (root / 'job-copy').write_text(path.read_text())
    (pathlib.Path(job['notes_dir']) / (job['result_id'] + '.md')).write_text('Result')
    import shutil
    shutil.rmtree(path.parent)
"#,
        );
        let dispatch = Dispatch {
            agent: "codex".into(),
            task: "task".into(),
            prompt: job(&fixture.0, "codex").prompt,
        };
        let result = dispatch
            .launch_with(
                &herdr,
                Path::new("/tmp/docket with 'quotes'"),
                "w7",
                &fixture.0,
            )
            .await
            .unwrap();
        assert!(result.exists());
        let calls = std::fs::read_to_string(fixture.0.join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 2);
        assert!(!calls.contains("$(touch"));
        let sent: Job =
            serde_json::from_slice(&std::fs::read(fixture.0.join("job-copy")).unwrap()).unwrap();
        assert!(sent.prompt.contains("Result destination:"));
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn command_acknowledgements_need_no_json_but_creation_does() {
        let fixture = WorkDir::create().unwrap();
        let empty = script(&fixture.0, "empty", "pass");
        run(&empty, &["pane", "run"]).await.unwrap();
        assert!(run_json(&empty, &["tab", "create"]).await.is_err());
        let failed = script(
            &fixture.0,
            "failed",
            "import sys\nprint('submission rejected', file=sys.stderr)\nsys.exit(1)",
        );
        let error = run(&failed, &["pane", "run"]).await.unwrap_err();
        assert!(
            error.to_string().contains("submission rejected"),
            "{error:#}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn save_failure_preserves_reply_and_does_not_close_tab() {
        let fixture = WorkDir::create().unwrap();
        let work = WorkDir::create().unwrap();
        let invalid_root = fixture.0.join("not-a-directory");
        std::fs::write(&invalid_root, "occupied").unwrap();
        let job = job(&invalid_root, "codex");
        let path = work.0.join("job.json");
        std::fs::write(&path, serde_json::to_vec(&job).unwrap()).unwrap();
        let agent = script(
            &fixture.0,
            "agent",
            "import pathlib\npathlib.Path('reply.md').write_text('Do not lose this response')",
        );
        let herdr = script(&fixture.0, "herdr", "raise RuntimeError('must not close')");
        let err = run_worker_with(&path, Some(&agent), &herdr)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("worker files remain"));
        assert!(work.0.join("reply.md").is_file());
    }
}
