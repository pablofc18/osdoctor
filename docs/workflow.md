# Workflow

How a change goes from an ask to a merged pull request.
It applies to every change, by a person or an agent.

## 1. Plan first

Before any edit, write a plan in `.plans/<branch-name>.md` and show it to the maintainer:

- **Intent**: the ask, in the maintainer's own words.
- **What changes**: the files and behavior that will change.
- **Verified by**: how the result will be proven: the end-to-end run as a user would do it, and the tests.
- **Risk**: what could break, and who would notice.
- **Not doing**: what is left out on purpose, and open questions.

Implementation starts only after the maintainer approves the plan, and then follows it; a change of course updates the plan and is shown again.
`.plans/` is excluded through `.git/info/exclude`: a plan is working material and is never committed.

## 2. Confirm you can deliver

Before the first edit, confirm with the cheapest call that changes nothing that the work can be delivered and proven: `gh auth status`, `git push --dry-run`, `cargo --version`, and the libsystemd and libalpm libraries for the feature builds.
A gap only the maintainer can close (a sign-in, an access, a decision) is raised now, not at the end.

## 3. Build only what was asked

- Work on a branch named `type/short-name` (`checks/`, `cli/`, `fix/`, `docs/`, `packaging/`), never on `main`.
- When the ask rests on a premise that turns out to be untrue, build only what the ask's words cover and ask before any extra work, naming the mismatch and what it would take.
- A bug fix starts by reproducing the bug the way a user meets it (for example a fake `systemctl` that sleeps, first on `PATH`), before changing code.
- Commit subjects are `type(scope): summary`. Never squash or rewrite commits that are already pushed.

## 4. Before the pull request

1. Bring the branch up to date with `main` and resolve any overlap.
2. Read the whole diff once against the ask and the plan; revert or name every change they did not ask for.
3. Update every document the change makes stale, in the same change: [`docs/`](./), the README, [`man/osdoctor.1`](../man/osdoctor.1), [`examples/`](../examples/).
4. Prove the intent end to end: build the binary and run the commands a user would, on this machine, and keep the output as evidence. Evidence goes in the pull request description, never in a commit.
5. Run the local gate in [`testing.md`](testing.md) after the last edit.

### Tests a change adds or edits

- Each one is run once against code it should reject (without the change, or with the guarded behavior broken), seen to fail, then the code is restored.
- Each one then passes 10 runs in a row with no retries (`cargo test <name>` in a loop).
- A test the change adds or edits is never called a flake.
- Weakening, skipping or deleting a test that existed before the change needs the maintainer's approval.

## 5. Care levels

| Care | When | What it adds |
| --- | --- | --- |
| Default | every change | the steps above |
| Careful | only when the maintainer asks for it | an independent review of the committed diff with `/code-review` before the pull request is opened; real findings are fixed, the rest are answered, and the review's outcome goes in Verified |

Careful suits changes to the subprocess layer ([`util/exec.rs`](../src/util/exec.rs)), the FFI backends and the config parser.

## 6. The pull request is the report

The description follows [`.github/pull_request_template.md`](../.github/pull_request_template.md) and opens with `Closes #N` when an issue exists:

- **Intent**: why the change exists, in the ask's words.
- **What changed**: the behavior a user or a script sees, then the code.
- **Verified**: the commands run and what they showed, the end-to-end run, the break-then-pass of each new test.
- **Risk**: what could go wrong and how it would show.
- **Not done**: what was left out and why, or "Nothing".

No agent attribution in commits or the description.

## 7. When CI fails

Read the failed step and its log, state a diagnosis, and fix it on the same branch.
Rerun a job without a code change only with evidence that the same test fails on an untouched `main` or that the failure is outside the change; never rerun blind.
A failure the change did not cause, such as a lint or a flaky test, is still fixed, in its own commit.

## 8. After the merge

The plan in `.plans/` can be deleted; anything it decided that still holds belongs in [`docs/`](./) (usually [`decisions.md`](decisions.md)) before the merge.
