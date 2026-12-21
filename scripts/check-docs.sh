#!/usr/bin/env bash
# Verify user-facing docs match the code that implements them.
#
# Checks:
#   - every `Settings` field is documented in README.md, has a default, and is
#     present in settings.example.json, with matching README defaults;
#   - every Ctrl shortcut handled by `consume_key` or an explicitly listed
#     manual binding has a README Controls row (and no Controls row documents a
#     shortcut the code no longer handles);
#   - agent approval decisions and exec risk levels are documented in
#     docs/SECURITY-AGENT.md;
#   - the footer minimum width in README.md matches FOOTER_MIN_WIDTH;
#   - README.md documents mouse divider resizing and persisted split layout
#     trees in the pane and session sections.
#   - README.md documents session schema versions, legacy migration, and
#     recovery of unsupported or corrupt workspace files.
#   - SSH connection docs exist and cover the config source, marker setting and
#     system-client credential boundary.
#   - project environment docs cover supported files, explicit loading,
#     redaction and the footer/palette indicator.
#
# Run locally before opening a PR:
#
#   scripts/check-docs.sh
#
# `cargo test` runs this through tests/docs_scripts.rs, so drift fails CI even
# before the optional agent-docsync workflow is wired.
#
# The release-please Release PR owns CHANGELOG.md, so a feat/fix commit does not
# need a hand-written changelog entry here.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --root)
      [ "$#" -ge 2 ] || { echo "error: --root needs a directory" >&2; exit 2; }
      ROOT="$(cd -- "$2" && pwd)"
      shift 2
      ;;
    -h|--help)
      echo "usage: scripts/check-docs.sh [--root DIR]"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if ! command -v jq >/dev/null 2>&1; then
  echo "error: jq is required to check settings.example.json" >&2
  exit 2
fi

TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

status=0

fail() {
  echo "error: $*" >&2
  status=1
}

# Sort one item per line and drop blanks so comma-based comparisons are stable.
sorted_file() {
  local source="$1"
  local target="$2"
  if [ ! -f "$source" ]; then
    : > "$target"
    return
  fi
  sed '/^[[:space:]]*$/d' "$source" | sort -u > "$target"
}

report_missing() {
  local label="$1"
  local missing="$2"
  [ -n "$missing" ] || return 0
  status=1
  printf 'error: %s is missing:\n' "$label" >&2
  printf '%s\n' "$missing" | sed 's/^/  - /' >&2
}

report_extra() {
  local label="$1"
  local extra="$2"
  [ -n "$extra" ] || return 0
  status=1
  printf 'error: %s lists entries the code does not have:\n' "$label" >&2
  printf '%s\n' "$extra" | sed 's/^/  - /' >&2
}

# Compare the Settings struct (the expected set) with another source list.
compare_with_settings() {
  local label="$1"
  local actual_file="$2"
  local description="$3"
  local missing extra
  missing="$(comm -23 "$TMP/settings-fields" "$actual_file")"
  extra="$(comm -13 "$TMP/settings-fields" "$actual_file")"
  report_missing "$description" "$missing"
  report_extra "$description" "$extra"
  if [ -n "$missing" ] || [ -n "$extra" ]; then
    echo "  hint: $label must list the same keys as pub struct Settings" >&2
  fi
}

settings_src="$ROOT/src/settings.rs"
sample_json="$ROOT/settings.example.json"
readme="$ROOT/README.md"
security_doc="$ROOT/docs/SECURITY-AGENT.md"

# 1. Settings fields: struct, defaults, sample JSON, and README table.
if [ ! -f "$settings_src" ]; then
  fail "missing $settings_src"
else
  awk '
    /^pub struct Settings \{/ { in_struct = 1; next }
    in_struct && /^}/ { exit }
    in_struct && /^[[:space:]]*pub [A-Za-z_][A-Za-z0-9_]*:/ {
      line = $0
      sub(/^[[:space:]]*pub /, "", line)
      sub(/:.*/, "", line)
      print line
    }
  ' "$settings_src" > "$TMP/settings-fields-raw"
  sorted_file "$TMP/settings-fields-raw" "$TMP/settings-fields"

  if [ ! -s "$TMP/settings-fields" ]; then
    fail "could not read any fields from pub struct Settings"
  fi

  sed -n '/^impl Default for Settings {/,/^}/p' "$settings_src" |
    awk '/^[[:space:]]+[A-Za-z_][A-Za-z0-9_]*:/ {
      line = $0
      sub(/^[[:space:]]+/, "", line)
      sub(/:.*/, "", line)
      print line
    }' > "$TMP/settings-defaults-raw"
  sorted_file "$TMP/settings-defaults-raw" "$TMP/settings-defaults"
  compare_with_settings "Settings::default" "$TMP/settings-defaults" "Settings::default"

  if [ ! -f "$sample_json" ]; then
    fail "missing $sample_json"
  else
    jq -r 'keys[]' "$sample_json" > "$TMP/settings-sample-raw"
    sorted_file "$TMP/settings-sample-raw" "$TMP/settings-sample"
    compare_with_settings "settings.example.json" "$TMP/settings-sample" "settings.example.json"
  fi

  if [ ! -f "$readme" ]; then
    fail "missing $readme"
  else
    : > "$TMP/settings-readme-defaults-raw"
    awk -v defaults="$TMP/settings-readme-defaults-raw" '
      /^## Settings file/ { in_section = 1; next }
      in_section && /^## / { exit }
      in_section && /^\|/ {
        line = $0
        if (line ~ /^\|[ -]+\|/) next
        count = split(line, cells, "|")
        if (count >= 2 && match(cells[2], /`[A-Za-z_][A-Za-z0-9_]*`/)) {
          key = substr(cells[2], RSTART + 1, RLENGTH - 2)
          print key
          if (count >= 4) {
            value = cells[3]
            gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
            gsub(/`/, "", value)
            sub(/^"/, "", value)
            sub(/"$/, "", value)
            sub(/\.0$/, "", value)
            printf "%s\t%s\n", key, value > defaults
          }
        }
      }
    ' "$readme" > "$TMP/settings-readme-raw"
    sorted_file "$TMP/settings-readme-raw" "$TMP/settings-readme"
    if [ ! -s "$TMP/settings-readme" ]; then
      fail "README.md has no '## Settings file' key table"
    else
      compare_with_settings "README.md Settings file table" "$TMP/settings-readme" "README.md Settings file table"
      if [ -f "$sample_json" ]; then
        jq -r 'to_entries[] | "\(.key)\t\(.value | tojson)"' "$sample_json" |
          awk -F '\t' '{
            value = $2
            sub(/^"/, "", value)
            sub(/"$/, "", value)
            sub(/\.0$/, "", value)
            printf "%s\t%s\n", $1, value
          }' | sort > "$TMP/settings-sample-defaults"
        sort "$TMP/settings-readme-defaults-raw" > "$TMP/settings-readme-defaults"
        if ! diff -u "$TMP/settings-sample-defaults" "$TMP/settings-readme-defaults" \
          > "$TMP/settings-defaults.diff"; then
          status=1
          echo "error: README.md Settings file defaults do not match settings.example.json:" >&2
          sed 's/^/  /' "$TMP/settings-defaults.diff" >&2
        fi
      fi
    fi
  fi
fi

# 2. Controls table: compare Ctrl shortcuts handled in src with README rows.
README_CONTROLS="$TMP/readme-controls"
SOURCE_CONTROLS="$TMP/source-controls"
: > "$README_CONTROLS"
: > "$SOURCE_CONTROLS"

if [ -f "$readme" ]; then
  awk '
    /^## Controls/ { in_table = 1; next }
    in_table && /^## / { exit }
    in_table && /^\|/ { print }
  ' "$readme" | grep -oE 'Ctrl\+[A-Za-z0-9+]+' | sed 's/+$//' | sort -u > "$README_CONTROLS" || true
fi

controls_source="$TMP/controls-source.txt"
: > "$controls_source"
while IFS= read -r file; do
  # Join lines so multi-line consume_key calls are visible, and drop line
  # comments so examples in comments do not count as bindings.
  sed -e 's://.*$::' "$file" | tr '\n' ' ' >> "$controls_source"
  printf '\n' >> "$controls_source"
done < <(find "$ROOT/src" -type f -name '*.rs' | sort)

grep -oE 'consume_key\([^)]*\)' "$controls_source" | while IFS= read -r call; do
  case "$call" in
    *Modifiers::COMMAND*|*Modifiers::CTRL*) ;;
    *) continue ;;
  esac
  mods="${call#*consume_key(}"
  mods="${mods%%)*}"
  key="${mods##*egui::Key::}"
  key="${key%%[^A-Za-z0-9]*}"
  [ -n "$key" ] || continue
  prefix="Ctrl"
  case "$mods" in
    *Modifiers::SHIFT*) prefix="Ctrl+Shift" ;;
  esac
  printf '%s+%s\n' "$prefix" "$key" >> "$SOURCE_CONTROLS"
done || true

# Bindings rebuilt outside consume_key. Keep these in step with keymap.rs and
# the palette/link handlers.
if grep -Fq 'primary_shift_key' "$ROOT/src/app/keymap.rs" 2>/dev/null; then
  printf '%s\n' 'Ctrl+Shift+C' 'Ctrl+Shift+V' 'Ctrl+Shift+X' >> "$SOURCE_CONTROLS"
fi
if grep -Fq 'fn ctrl_backspace_bindings' "$ROOT/src/app/keymap.rs" 2>/dev/null; then
  printf '%s\n' 'Ctrl+Backspace' >> "$SOURCE_CONTROLS"
fi
if grep -Fq 'i.key_pressed(egui::Key::K)' "$ROOT/src/app/shortcuts.rs" 2>/dev/null; then
  printf '%s\n' 'Ctrl+K' >> "$SOURCE_CONTROLS"
fi
if grep -Fq 'fn is_link_modifier' "$ROOT/src/app/terminal_panel.rs" 2>/dev/null; then
  printf '%s\n' 'Ctrl+Click' >> "$SOURCE_CONTROLS"
fi

# Raw key_pressed checks and rebuilt egui_term bindings bypass the consume_key
# parser above. Fail closed on new instances so a shortcut cannot silently miss
# its README Controls row. Ctrl+K and Ctrl+Shift+P are the known key_pressed
# keys and are already covered by the manual entry and consume_key scan.
while IFS= read -r key; do
  [ -n "$key" ] || continue
  case "$key" in
    K|P) ;;
    *)
      fail "key_pressed(egui::Key::$key) bypasses the Controls check; add it to the manual bindings and README.md Controls"
      ;;
  esac
done < <(
  grep -oE 'key_pressed\(egui::Key::[A-Za-z0-9_]+\)' "$controls_source" |
    sed -E 's/.*egui::Key::([A-Za-z0-9_]+)\).*/\1/' |
    sort -u
)
binding_count="$(grep -oF 'Binding {' "$controls_source" | wc -l | tr -d ' ' || true)"
if [ "$binding_count" -gt 1 ]; then
  fail "found $binding_count egui_term::Binding structs; add each shortcut to the manual bindings and README.md Controls"
fi

sort -u "$SOURCE_CONTROLS" -o "$SOURCE_CONTROLS"
report_missing "README.md Controls table" "$(comm -23 "$SOURCE_CONTROLS" "$README_CONTROLS")"
report_extra "README.md Controls table" "$(comm -13 "$SOURCE_CONTROLS" "$README_CONTROLS")"
if ! cmp -s "$SOURCE_CONTROLS" "$README_CONTROLS"; then
  echo "  hint: add or remove the matching row under '## Controls' in README.md" >&2
fi

# 3. Agent security docs: approval decisions and risk levels.
if [ ! -f "$security_doc" ]; then
  fail "missing $security_doc"
else
  permission_src="$ROOT/src/app/tools_turn.rs"
  if [ ! -f "$permission_src" ]; then
    fail "missing $permission_src"
  else
    sed -n '/^pub enum PermissionDecision {/,/^}/p' "$permission_src" |
      sed -n 's/^[[:space:]]*\([A-Za-z][A-Za-z0-9]*\),\{0,1\}[[:space:]]*$/\1/p' > "$TMP/permission-variants"
    if [ ! -s "$TMP/permission-variants" ]; then
      fail "could not read PermissionDecision variants from $permission_src"
    else
      while IFS= read -r variant; do
        [ -n "$variant" ] || continue
        case "$variant" in
          AllowOnce) needle='**Run**' ;;
          AllowAlways) needle='**Always allow this command in this directory**' ;;
          Deny) needle='**Deny**' ;;
          *)
            fail "PermissionDecision::$variant is new; document it in docs/SECURITY-AGENT.md"
            continue
            ;;
        esac
        if ! grep -Fq -- "$needle" "$security_doc"; then
          fail "docs/SECURITY-AGENT.md is missing PermissionDecision::$variant ($needle)"
        fi
      done < "$TMP/permission-variants"
    fi
  fi

  exec_src="$ROOT/crates/repterm-core/src/exec.rs"
  if [ ! -f "$exec_src" ]; then
    fail "missing $exec_src"
  else
    sed -n '/^pub enum ExecRisk {/,/^}/p' "$exec_src" |
      sed -n 's/^[[:space:]]*\([A-Za-z][A-Za-z0-9]*\),\{0,1\}[[:space:]]*$/\1/p' > "$TMP/risk-variants"
    if [ ! -s "$TMP/risk-variants" ]; then
      fail "could not read ExecRisk variants from $exec_src"
    else
      while IFS= read -r risk; do
        [ -n "$risk" ] || continue
        if ! grep -Fq "| $risk |" "$security_doc"; then
          fail "docs/SECURITY-AGENT.md command policy table is missing ExecRisk::$risk"
        fi
      done < "$TMP/risk-variants"
    fi
  fi
fi

# 4. Footer minimum width mentioned in the README.
footer_src="$ROOT/src/app/footer.rs"
if [ ! -f "$footer_src" ]; then
  fail "missing $footer_src"
elif [ -f "$readme" ]; then
  footer_width="$(sed -n 's/.*FOOTER_MIN_WIDTH: f32 = \([0-9][0-9.]*\).*/\1/p' "$footer_src" | head -n 1)"
  if [ -z "$footer_width" ]; then
    fail "could not read FOOTER_MIN_WIDTH from src/app/footer.rs"
  else
    footer_width="${footer_width%.0}"
    if ! grep -Fq "narrower than ${footer_width} px" "$readme"; then
      fail "README.md footer text does not mention the FOOTER_MIN_WIDTH of ${footer_width} px"
    fi
  fi
fi

# 5. Pane layout and session docs: keep resize controls and persisted split
# tree migration documented after the mixed-layout change.
if [ -f "$readme" ]; then
  # Read each section fully instead of piping into `grep -q`: with
  # `set -o pipefail`, grep's early exit can SIGPIPE the writer and fail the
  # check even when the text is present.
  split_panes_docs="$(sed -n '/^### Split panes/,/^## /p' "$readme")"
  if ! printf '%s\n' "$split_panes_docs" | grep -Ei 'divider.*resiz|resiz.*divider' >/dev/null; then
    fail "README.md Split panes section must document divider resizing"
  fi
  session_docs="$(sed -n '/^## Sessions and workspaces/,/^## /p' "$readme")"
  if ! printf '%s\n' "$session_docs" | grep -Ei 'split tree' >/dev/null; then
    fail "README.md Sessions and workspaces section must document persisted split trees"
  fi
  for needle in 'schema version' 'Version 1' 'unsupported newer version' 'recovery copy' 'refuses to overwrite'; do
    if ! printf '%s\n' "$session_docs" | grep -F -- "$needle" >/dev/null; then
      fail "README.md Sessions and workspaces section is missing: $needle"
    fi
  done
fi

# 6. SSH workflow docs: host picker, marker opt-in and credential boundary.
if [ -f "$readme" ]; then
  if ! grep -Fq '### SSH connections' "$readme"; then
    fail "README.md is missing the '### SSH connections' section"
  fi
  for needle in '.ssh/config' 'ssh_marker_channel' 'does not persist passwords or private key contents'; do
    if ! grep -Fq -- "$needle" "$readme"; then
      fail "README.md SSH docs are missing: $needle"
    fi
  done
else
  fail "missing $readme"
fi

# 7. Project environment docs: supported sources, explicit loading, redaction
# and footer/palette state.
if [ -f "$readme" ]; then
  if ! grep -Fq '### Project environments' "$readme"; then
    fail "README.md is missing the '### Project environments' section"
  fi
  for needle in '.envrc' 'mise.toml' '.config/mise/config.toml' 'flake.nix' 'shell.nix' \
    'never executes' 'explicit' '<redacted>' 'not loaded' 'loaded' 'env <tool>'; do
    if ! grep -Fq -- "$needle" "$readme"; then
      fail "README.md project environment docs are missing: $needle"
    fi
  done
else
  fail "missing $readme"
fi

if [ "$status" -ne 0 ]; then
  echo "docs drift detected; update the README, sample settings, or security docs" >&2
  exit 1
fi

echo "docs match code"
