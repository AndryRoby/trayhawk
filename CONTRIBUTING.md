# Contributing

Thank you for helping. Small, focused changes are the easiest to review. For anything bigger, open an issue first.

## Sign your commits (DCO)

Every commit needs a `Signed-off-by` line that says you have the right to submit the change under the project license
(MIT). Add it with:

```
git commit -s
```

The text you agree to is the [Developer Certificate of Origin 1.1](https://developercertificate.org/).

## Style

- Format with `cargo fmt` (the settings are in `rustfmt.toml`).
- `cargo clippy --release --all-targets -- -D warnings` must pass with no warnings.
- Code, comments and documents are in English. Translations live only in `src/i18n.rs`; every new text there needs
  an English and a Slovak entry with the same number of `{}` placeholders.

## Tests

- `cargo test --release` must pass. Some tests start `cmd`, Windows PowerShell and, if it is installed, Git Bash, as Claude
  Code does.
- Tests write only under `std::env::temp_dir().join("trayhawk")`. They never touch a real `.claude*` folder,
  `%APPDATA%\TrayHawk`, `%LOCALAPPDATA%\TrayHawk`, the registry or the source folder. A test that starts PowerShell with a
  made-up home sets `PSModuleAnalysisCachePath`, otherwise PowerShell leaves its module list in the working folder.
- Add a test for every fix and every new behavior. A new structure for Win32 gets a `size_of` test.

## Dependencies

TrayHawk has no crates besides the standard library, on purpose: it keeps the program small and easy to audit. Please do
not add any.

## Privacy

Keep the promises in [PRIVACY.md](PRIVACY.md): no network, no credentials, nothing from a transcript written to disk except an image copy that the user opens (see PRIVACY.md).
