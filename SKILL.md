---
name: cw-cli
description: Use cw to review a Courseworks AES workspace, submit graded agent edits, and verify the same run with server builds and QEMU smoke tests.
---

# Courseworks agent workflow

Use this workflow in Orca, Codex, Claude or Antigravity. Keep the real workspace and grading history on AES.

1. Check `cw whoami --json` and `cw runs --json`. Confirm the intended account and workspace. Keep credentials out of logs and prompts. If work is active, inspect `cw trace RUN_ID --json` before proceeding.
2. Use `cw mirror --dir ./course-review --json` to populate a dedicated, read-only review copy. Inspect it with IDE navigation, search and `git -C ./course-review log -p`. Read live paths with `cw tree` or `cw cat PATH`.
3. For authorized changes, describe the exact objective, remote paths, constraints and acceptance checks in `cw run --json`. Supply the prompt through `--stdin` or `--file`. Use `--open-file` for remote context and `--attach` for authorized supporting material. Capture stdout separately from live trace messages on stderr.
4. Check the exit status and `.run.status`. Record `.run.id` and review `.run.finalAnswerMarkdown`, `.trace` and `.mirror`. The configured mirror refreshes automatically. Check the returned commit before comparing it with the prior snapshot.
5. Verify against that exact ID. Inspect `.buildRun.status` and require `success` before smoke. Check `.qemuSmokeRun.status` and report the real run ID, verification results and any unresolved errors.

```sh
set -e
result=$(cw run --json --stdin < task.md)
run_id=$(printf '%s\n' "$result" | jq -er '.run.id')
cw build --json "$run_id"
cw smoke --json "$run_id"
```

If a request disconnects, inspect `cw runs --json` and `cw trace RUN_ID --json` before retrying. A mirror failure can follow a successful run. Retry `cw mirror` separately. Use another `cw run` for corrections. Reserve `cw restore` and `cw stop` for explicitly authorized recovery.

Never edit the mirror, upload a replacement workspace, reset the session, or use a lab shell for graded changes or validation. Only the server agent ties edits to an actual run ID. Use `cw context --json` for context usage and `cw compact --json` when compaction is appropriate.
