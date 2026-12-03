# Development

## Build

```sh
cargo build --release
```

Markdown detection and fixing come from the [`markdown-fixer`](https://crates.io/crates/markdown-fixer) crate on crates.io; see [Dependencies](#dependencies).

When `./install.sh` is run from a source checkout, it builds the local source and configures Karabiner-Elements to call:

```text
<repo>/target/release/dedent-paste
```

When `install.sh` is run from the one-line installer in `README.md`, it runs the latest cargo-dist shell installer and configures Karabiner-Elements to call:

```text
$HOME/.local/bin/dedent-paste
```

## Test

```sh
cargo fmt --check
cargo test --locked
cargo build --release --locked
```

Tests named `markdown_fix_*` in `src/lib.rs` exercise `markdown_fixer::fix_document`. Their expected text comes from the reference `markdown-fixer.mjs` run with `ignoreRules: ['MDX002', 'MDX003']` and `cjkTypography: true`, so a failure there is a parity bug to report to markdown-fixer rather than a wrong expectation. `normalize_changes_non_markdown_output_only_by_cjk_spacing` replays every input of the dedent tests through `normalize_text` and requires that text not detected as Markdown either stays byte-identical or differs only in ASCII spacing and paired full-width parentheses (the CJK prose pass). It also requires `normalize_text(input, false)` to stay byte-identical, because `--no-markdown` is the master switch.

## Installer behavior

`install.sh` installs (or builds) the binary and then runs `dedent-paste --install`, so the Karabiner-Elements logic lives in one place for every install channel (installer script, Homebrew, npm). Python 3 is no longer required.

On macOS, `dedent-paste --install`:

1. Determines its own path with `std::env::current_exe()`, keeping the invoked path (for Homebrew this is the stable `bin/` symlink) and rewriting `Cellar/<formula>/<version>/` paths to the version-independent `opt/<formula>/` path (`karabiner::stable_binary_path`).
2. Builds the rule from `examples/macos/paste-dedent-plain-text.json`, which is embedded at compile time with `include_str!`, and rewrites every `shell_command` to point at that path. Paths with unsafe characters are single-quoted.
3. Writes the complex modification asset:

   ```text
   ~/.config/karabiner/assets/complex_modifications/paste-dedent-plain-text.json
   ```

4. Backs up the active Karabiner configuration before modifying it:

   ```text
   ~/.config/karabiner/karabiner.json.bak-YYYYMMDDHHMMSS
   ```

5. Installs the rule into the selected profile. Existing rules are matched by whether any manipulator's `shell_command` contains `dedent-paste` (not by description); the first match is replaced in place and further matches are removed.
6. Lints the asset with `karabiner_cli` if it is available.

`dedent-paste --uninstall` removes matching rules from every profile (with the same backup) and deletes the asset file.

The pure JSON manipulation is in `src/karabiner.rs` and is unit tested; macOS file-system access is in `src/setup.rs`. Both setup flags also support Windows; other platforms return an unsupported-platform error.

Because releases before 0.4.0 ignore command-line arguments and would run the paste flow instead, `install.sh` refuses to call `--install` on a binary that does not contain the help text.

### Windows AutoHotkey setup

`dedent-paste --install` requires an existing AutoHotkey v2 or v1.1 Unicode interpreter, preferring v2. Discovery checks both registry views under HKCU/HKLM, standard user/system installation folders (including versioned subdirectories), and PATH. Executable version metadata determines the script version; file associations are not used. AutoHotkey is never downloaded automatically.

The Windows backend (`src/setup/windows.rs` and its embedded PowerShell helper) uses Windows PowerShell 5.1 for registry/version discovery, Windows known-folder resolution, and startup shortcuts through the Unicode `IShellLinkW` / `IPersistFile` COM interfaces. The helper compiles its embedded C# interop declarations with PowerShell’s built-in `Add-Type`; shortcut loading and saving do not use WScript.Shell’s ANSI path handling. Paths are passed as environment data to an encoded command, not interpolated into PowerShell source. Native Windows APIs identify the running script by its full path and AutoHotkey window class; stopping it uses WM_CLOSE with a timeout and never kills unrelated AutoHotkey processes.

The script is rendered from the matching `examples/windows/` file, with an ownership header, UTF-8 BOM, and the current executable's absolute path. It is saved at `%LOCALAPPDATA%\dedent-paste\dedent-paste-win-v.ahk`. A `dedent-paste.lnk` shortcut in the current user's Startup known folder points directly to the selected interpreter. Setup also starts the script immediately and verifies its window and process. Run setup without elevation.

The shared lifecycle in `src/setup/autohotkey.rs` validates ownership before modifications, backs up changed scripts as `.bak-<timestamp>-<counter>`, and restores previous files and the previously running interpreter on failure. Reinstall refreshes the paths and restarts the managed instance. A Windows file-sharing lock serializes setup operations; its `setup.lock` file may remain after uninstall. Uninstall needs no interpreter installation: it stops the managed instance, backs up and removes its script, and removes the owned shortcut. Missing resources are harmless; unrelated files and scripts are preserved.

Package installers and Windows self-update do not invoke setup automatically. Rerun `--install` after moving either executable or to refresh the generated integration.

Lifecycle tests use temporary directories and an injected desktop implementation, so ordinary `cargo test --locked` needs neither AutoHotkey nor a GUI. The Windows CI job also runs the native shortcut round-trip regression test in a temporary directory containing Chinese characters, an apostrophe, and spaces, verifying shortcut creation and ownership validation without launching AutoHotkey. For Windows manual acceptance, test v1-only, v2-only, and both installed: Win+V immediately, login startup, reinstall without duplicate instances, missing-interpreter instructions, and uninstall while an unrelated script continues running. Include paths with spaces and non-ASCII characters and verify customized managed scripts survive in backups.

## Self-update behavior (`dedent-paste update`)

`dedent-paste update` allows standalone installations to update themselves to the latest published release.

The update flow:

1. Resolves `current_exe()` and classifies the install method (`update::detect_install_method`):
   - Homebrew (`Cellar`, `/opt/homebrew/`, `/.linuxbrew/`)
   - npm (`node_modules`, `/.nvm/`, `/npm/`, `/npm-global/`)
   - Cargo (`.cargo/bin`)
   - Local build (`target/debug/`, `target/release/`)
   - Standalone binary (e.g. `~/.local/bin/dedent-paste`)
2. Fetches the latest release version from `dist-manifest.json` (downloaded from GitHub Releases; no GitHub API rate limits), with a fallback to the GitHub Releases API.
3. Compares SemVer versions (`update::is_newer_version`).
4. If `--check` (or `-c`) is passed: reports whether an update is available along with the recommended command for the detected install method, then exits 0.
5. If the current version is already up to date and `--force` (or `-f`) is not set: prints that the tool is up to date and exits 0.
6. If the installation was managed by a package manager (Homebrew, npm, Cargo) or is a local build, returns an actionable error directing the user to use the proper tool or skipping the update.
7. For standalone installations:
   - macOS / Linux: downloads the latest `dedent-paste-installer.sh` using `ureq` and pipes it to `sh -s -- --quiet` with `DEDENT_PASTE_INSTALL_DIR` set to the binary's directory and `INSTALLER_NO_MODIFY_PATH=1`. On macOS, it re-runs `--install` on the new binary so Karabiner-Elements rules stay in sync.
   - Windows: renames the running `.exe` to `.exe.old`, downloads `dedent-paste-installer.ps1`, and invokes PowerShell with `DEDENT_PASTE_INSTALL_DIR` set. If the installer fails, it restores `.exe.old`; if it succeeds, it removes `.exe.old`.

Pure SemVer, manifest parsing, and install-method detection live in `src/update.rs` with unit tests.

## Karabiner rule

```json
{
  "description": "Option+V：執行 dedent-paste",
  "manipulators": [
    {
      "from": {
        "key_code": "v",
        "modifiers": { "mandatory": ["left_option"] }
      },
      "to": [
        {
          "shell_command": "$HOME/.local/bin/dedent-paste"
        }
      ],
      "type": "basic"
    }
  ]
}
```

## Paste sequence (macOS)

`run()` in `src/main.rs` performs, in order:

1. Resolve `PasteSettings` (`lib.rs::resolve_paste_settings`) from `--no-paste` / `--paste-delay-ms` / `--no-markdown` and the `DEDENT_PASTE_NO_PASTE` / `DEDENT_PASTE_PASTE_DELAY_MS` / `DEDENT_PASTE_MARKDOWN` environment variables. Flags win.
2. Take a non-blocking exclusive `flock` on `$TMPDIR/dedent-paste.lock` (`platform::try_lock_single_instance`). If another instance holds it, log one info line and exit 0. This stops key-repeating hotkey managers (skhd) from spawning many pasting processes.
3. Read the clipboard, run `lib.rs::normalize_text` (see [Markdown normalization](#markdown-normalization)), and write the result back (or run the Gemini image path).
4. `finish_paste`: return early on `--no-paste`; otherwise `platform::wait_for_modifiers_released` polls `CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState)` every 10 ms until Shift/Control/Option/Command are all clear or 1 s has passed, then sleeps for the configured delay, then sends `Command+V` via `osascript`.

`CGEventSourceFlagsState` and `flock` are declared with raw `extern "C"` blocks (CoreGraphics framework and libSystem respectively) to avoid adding binding crates. Reading modifier state needs no Accessibility or Input Monitoring permission.

Why the wait matters: when Karabiner runs the `shell_command`, the physical Option key is usually still down. A `Command+V` posted at that moment reaches the target app as `Command+Option+V`, which most apps ignore or treat as "paste and match style", even though `osascript` exits 0. See issue #1.

Windows and other platforms implement `wait_for_modifiers_released` and `try_lock_single_instance` as no-ops: the documented AutoHotkey scripts already `KeyWait` for the Win keys and use `RunWait`, and AutoHotkey runs one hotkey thread at a time.

## Markdown normalization

`lib.rs::normalize_text(input, markdown)` is the pure text pipeline shared by macOS and Windows:

1. `dedent_text` (including prompt unwrapping and the single-line trailing-newline rule).
2. If `markdown` is enabled, `markdown_fixer::detect::looks_like_markdown` on the dedented text. Detection is deliberately conservative: code, logs, stack traces, diffs, JSON, YAML, TOML and XML are vetoed.
3. If the text is not Markdown, `looks_like_cjk_prose` (in `src/lib.rs`) decides whether the CJK prose pass runs. It requires a Han majority (at least 25% of visible characters), CJK sentence punctuation, and no structural, log, `key: value` or `name = value` lines. When it passes, `fix_document` runs with `rules: ["MDX091"]` only, so no other rule can touch non-Markdown text, and `only_cjk_spacing_changed` rejects the result unless every difference is ASCII spacing or a paired full-width parenthesis. Anything else falls back to the dedented text.
4. For Markdown, `markdown_fixer::fix_document` runs on the text without its trailing newlines, with `MDX002` (line endings) and `MDX003` (final newline) disabled so CRLF clipboards and the dedent trailing-newline behavior survive, while `heading_list_blank_lines` (`MDX033`) and `cjk_typography` (`MDX091`, Han/ASCII spacing and paired full-width parentheses) stay enabled. The original trailing newlines are then re-attached.
5. If markdown-fixer refuses (structural errors such as an unclosed HTML comment), the dedented text is used; this is not an error.

`--no-markdown` or `DEDENT_PASTE_MARKDOWN=0` / `false` / `off` / `no` disables steps 2 to 5, including the CJK prose pass. Other values, including an empty value, leave it enabled. The log line records only whether Markdown was detected, the detection signal names, the fix result, whether the CJK prose pass changed the text, and sizes.

## CI/CD

GitHub Actions runs CI on every push to `main` and every pull request, using `ubuntu-24.04` and `windows-latest`. The Ubuntu version is pinned to avoid automatic major-version migrations. Checkout uses `actions/checkout@v6` with the Node.js 24 runtime.

The version-release validation and dispatch jobs use the same pinned Ubuntu image and checkout action.

The CI workflow:

1. Checks out the repository.
2. Installs stable Rust.
3. Checks formatting.
4. Runs tests.
5. Builds the project.

The release flow uses cargo-dist:

1. `.github/workflows/version-release.yml` runs on pushes to `main` that modify `Cargo.toml`.
2. It compares the current package version with the previous pushed commit.
3. If the version changed and release `v<version>` does not already exist, it dispatches `.github/workflows/release.yml`.
4. The cargo-dist `Release` workflow builds archives and checksums for configured targets:
   - `aarch64-apple-darwin`
   - `x86_64-apple-darwin`
   - `aarch64-unknown-linux-gnu`
   - `x86_64-unknown-linux-gnu`
   - `x86_64-pc-windows-msvc`
5. The cargo-dist workflow uploads shell and PowerShell installers plus platform archives to GitHub Releases.
6. The `publish-homebrew-formula` job pushes the generated `Formula/dedent-paste.rb` to the Homebrew tap repo `doggy8088/homebrew-dedent-paste`. It authenticates with the `HOMEBREW_TAP_TOKEN` repository secret, which must be a GitHub token with `contents: write` access to the tap repo.

The one-line macOS installer downloads and runs:

```text
https://github.com/doggy8088/dedent-paste/releases/latest/download/dedent-paste-installer.sh
```

The corresponding Windows PowerShell installer is:

```text
https://github.com/doggy8088/dedent-paste/releases/latest/download/dedent-paste-installer.ps1
```

`dedent-paste` supports macOS and Windows at runtime:

- macOS uses `pbpaste`, `pbcopy`, and `osascript`, and is intended to be triggered by Karabiner-Elements.
- Windows uses native clipboard APIs and simulated `Ctrl+V`, and the hotkey integration in `README.md` uses AutoHotkey.
- Linux artifacts are still published by cargo-dist for consistency, but runtime clipboard/paste integration is not documented.

## Dependencies

`markdown-fixer` (the library crate of [markdown-fixer](https://github.com/doggy8088/markdown-fixer), published on crates.io) provides Markdown detection and safe fixes. Its default `render-guard` feature pulls in `pulldown-cmark` (without default features) to skip any fix that would change the rendered output. To try unreleased markdown-fixer changes locally, temporarily point the dependency at a checkout with `[patch.crates-io]` instead of committing a path dependency.

The Gemini image-to-text feature adds three runtime crates:

- `ureq` (blocking HTTP; rustls + bundled webpki roots — no OpenSSL, so it cross-compiles cleanly for all cargo-dist targets)
- `serde_json` (request/response JSON with correct escaping of user-provided prompts)
- `base64` (inline image payload encoding)

Windows-only, `image` (with only the `bmp` and `png` features) converts CF_DIB clipboard bitmaps to PNG. Clipboard image reading on macOS shells out to `osascript` and needs no extra crate. Keep new dependencies minimal and pure-Rust so the five cargo-dist release targets keep building.

## Homebrew tap

The Homebrew tap lives in a separate repository, <https://github.com/doggy8088/homebrew-dedent-paste>, and is checked out here as the `homebrew-tap/` git submodule for reference:

```sh
git submodule update --init
```

The formula is generated by cargo-dist (`installers` includes `homebrew` and `tap` is set in `dist-workspace.toml`) and committed to the tap by the release workflow. Do not edit `homebrew-tap/Formula/dedent-paste.rb` by hand; change `dist-workspace.toml` or the `description` / `homepage` fields in `Cargo.toml` and let the next release regenerate it.

cargo-dist has no support for Homebrew `caveats`, so the tap repo has its own workflow (`.github/workflows/caveats.yml`) that runs `scripts/add-caveats.py` after every formula push. It appends a `caveats` block reminding users to run `dedent-paste --install` for Karabiner-Elements, and skips formulas older than 0.4.0 because those binaries do not understand the flag. Edit the caveats text in that script, not in the formula.

To preview the formula locally run:

```sh
dist build --artifacts=global
cat target/distrib/dedent-paste.rb
```

The local preview has no `sha256` lines because the release archives are not present; CI fills them in.

After a release, refresh the submodule pointer with:

```sh
git submodule update --remote homebrew-tap
git add homebrew-tap
```

## GitHub Pages

The GitHub Pages site is in:

```text
public/
```

The `GitHub Pages` workflow deploys the static site on pushes to `main` that touch `public/**`. Use the workflow's `Run workflow` button (`workflow_dispatch`) to redeploy without a content change.
