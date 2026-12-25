---
name: cw-cli
description: Use cw to review a Courseworks AES workspace, submit graded agent edits, and verify the same run with server builds and QEMU smoke tests.
---

# Courseworks agent workflow

Use this workflow in Orca, Codex, Claude or Antigravity. Keep the real workspace and grading history on AES.

`cw tui` is for interactive human sessions in a TTY. Automated agents should use `cw … --json` and follow the explicit run ID. The TUI has no JSON mode.

1. Run `cw doctor --json` and inspect `.checks`. Confirm the intended account and workspace. Use `cw ai status --json` for model, class policy and quota, and `cw ai profiles --json` for personal profile IDs. Keep credentials out of prompts and logs. A low class quota (10% or less) triggers a warning and a nonzero doctor exit.
2. Use `cw mirror --dir ./course-review --json` to populate a dedicated, read-only review copy. Inspect it with IDE navigation, search and `git -C ./course-review log -p`. Read live paths with `cw tree` or `cw cat PATH`.
3. For authorized changes, describe the objective, remote paths, constraints and acceptance checks in `cw run --json` via `--stdin` or `--file`. Use `--open-file` for remote context or `--selection src/main.c:10-45` for an inclusive remote line range (1-based, at most 6,000 UTF-16 units). Use `--attach` for authorized supporting material. Capture stdout separately from live traces on stderr.
4. Check the exit status and `.run.status`. Record `.run.id` and review `.run.finalAnswerMarkdown`, `.trace` and `.mirror`. The configured mirror refreshes automatically. Check the returned commit before comparing it with the prior snapshot.
5. Verify against that exact ID. Inspect `.buildRun.status` and require `success` before smoke. Check `.qemuSmokeRun.status` and report the real run ID, verification results and any unresolved errors.

```sh
set -e
result=$(cw run --json --stdin < task.md)
run_id=$(printf '%s\n' "$result" | jq -er '.run.id')
cw build --json "$run_id"
cw smoke --json "$run_id"
```

If a run is active or the client disconnected, identify it with `cw runs --json`. Use `cw follow RUN_ID --detach-on-interrupt --json` to resume without resubmitting. Ctrl+C normally stops the remote agent. With the detach flag it leaves the run active. If only mirroring failed, retry `cw mirror` separately.

For authorized AI diagnostics, use `cw analyze build --run RUN_ID --json` or `cw analyze smoke --run RUN_ID --json`. Read `.buildRun.analysisMarkdown` or `.qemuSmokeRun.analysisMarkdown`. These requests use AI and add trace entries. The optional positional ID identifies an artifact. Use another `cw run` for corrections.

Use `cw ai test [--profile PROFILE_ID]` to check personal connectivity when requested. Change profiles (`cw ai use PROFILE_ID` or `cw ai use --class`) and effort (`cw ai effort LEVEL`) only when authorized. Check the effective settings afterwards. Reserve `cw restore`, `cw stop` and `cw logout` for explicit requests. `cw logout --all` removes the current config file.

Never edit the mirror, upload a replacement workspace, reset the session, or use a lab shell for graded changes or validation. Only the server agent ties edits to an actual run ID. Use `cw context --json` for context usage and `cw compact --json` when compaction is appropriate.
