<!-- Open pull requests against `dev`. Use a `type: subject` title, for example
     `fix: keep the cursor column after undo`. -->

## Summary

<!-- What does this change, and why? Link the issue it resolves, for example "Fixes #123":
     a pull request without one becomes a draft. -->

## Change type

- [ ] Bug fix
- [ ] Feature
- [ ] Performance
- [ ] Refactor
- [ ] Documentation
- [ ] Build / tooling

## Verification

<!-- Check what you ran, and name the platforms you tested on. -->

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo xtask test --all`
- [ ] Tested by hand on: <!-- macOS / Linux / Windows -->

## Screenshots

<!-- For visible changes, add before and after screenshots. Delete this section otherwise. -->

## AI assistance

<!-- If AI assistance was used, fill in both fields below with the specific model (including
     version/tier and thinking/reasoning effort, e.g. `Gemini 4 Carbon (High)`, `Claude Opus
     5.6 Max`, `GPT Astra 6.3 Ultra`) and the harness/tool (e.g. `Antigravity`, `Claude Code`,
     `Cursor`, `Codex`). Do not list AI tools as commit co-authors (`Co-Authored-By`). Delete
     this section if no AI assistance was used. -->

- AI Model: <!-- e.g. Gemini 4 Carbon (High) / Claude Opus 5.6 Max / GPT Astra 6.3 Ultra -->
- AI Harness: <!-- e.g. Antigravity / Claude Code / Cursor / Codex -->

## Checklist

- [ ] The change is focused and does not include unrelated refactoring or formatting.
- [ ] Tests cover high-value behavior without adding low-value tests (see [CONTRIBUTING.md](CONTRIBUTING.md)).
- [ ] New interface text is added in English (`en-US`) and Simplified Chinese (`zh-CN`).
- [ ] Startup time, memory use, and large files are not made slower (run `cargo xtask bench` when in doubt).
- [ ] I have read and agree to the [Contributor License Agreement](https://github.com/DEEIX-AI/Winc/blob/HEAD/.github/CLA.md).
