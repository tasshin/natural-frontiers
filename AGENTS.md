# Agent Guidelines

## Git Workflow

### Prefer Worktrees
- Prefer doing work in a dedicated git worktree on a topic branch rather than editing directly in the `main` checkout, especially for feature work, refactors, or parallel agent runs.
- Use your harness's worktree isolation if available, or create one alongside this repo:
  ```bash
  git worktree add ../natural-frontiers-<topic> -b <topic> main
  ```
- Fresh worktrees lack gitignored binary data (`data/continuum.bin`, `data/visual_4k.bin`, `data/raw/`), which `cargo test` and the app require. Symlink them from the main checkout right after creating a worktree:
  ```bash
  main_root="$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")"
  for f in continuum.bin visual_4k.bin raw; do
    [ -e "data/$f" ] || ln -s "$main_root/data/$f" "data/$f"
  done
  ```

### Always Commit Changes
- Always commit your changes before wrapping up a task; do not leave completed work sitting dirty in the working tree.
- Inspect `git status` and `git diff --staged` before committing so stray screenshots, scratch files, or unintended artifacts stay out of history.
- Keep commits focused with clear, descriptive messages matching existing repo history.

### Merge Directly to `main` When Finished
- Once work on a branch finishes and passes checks, merge it directly into `main` (no PR required unless explicitly requested):
  ```bash
  git -C "$main_root" merge --ff-only <topic>   # or rebase onto main first, then merge
  ```
- Before merging into the `main` checkout, check `git -C "$main_root" status` so you never clobber dirty state or collide with another active session.
- After merging, remove the temporary worktree and branch:
  ```bash
  git worktree remove ../natural-frontiers-<topic>
  git branch -d <topic>
  ```

## Verification
- Run `cargo test --release` before committing or merging code changes.
- When changing simulation balance, AI, or GPU PDE/rendering behavior, also run the relevant checks from `README.md`:
  - `cargo run --release --example soak_sim -- --days 500`
  - `cargo run --release --example continuum_smoke`
