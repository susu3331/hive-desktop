#!/usr/bin/env python3
"""Apply Hive's small Freefall edits (see patches/freefall-0.6.0.patch).

Done with text replacement instead of `git apply`, so it does not depend on the
line endings of the extracted archive or the runner's git config.

What it changes in clients/core/src/runner.rs:
  1. drive (whole-screen acting) is allowed when --yes (whole-screen consent) is given;
  2. that --yes also sets drive_consent, which the session sends to the brain.
"""
import sys
from pathlib import Path

src = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
runner = src / "clients" / "core" / "src" / "runner.rs"
text = runner.read_text(encoding="utf-8").replace("\r\n", "\n")

OLD1 = '''    if a.mode == Mode::Drive {
        return Err("drive mode needs the app's consent flow, which this headless client does not have".into());
    }
'''
NEW1 = '''    // Hive: drive (whole-screen acting) is enabled for our own bundled runs.
    // Consent is the Hive desktop app's whole-screen prompt plus --yes, so a
    // run without --yes still refuses to drive.
    if a.mode == Mode::Drive && !a.yes {
        return Err("drive mode needs --yes (whole-screen consent), which this run did not give".into());
    }
'''
OLD2 = "    cfg.mode = a.mode;\n"
NEW2 = '''    cfg.mode = a.mode;
    // Hive: --yes is the whole-screen consent for a drive session.
    if a.mode == Mode::Drive && a.yes {
        cfg.drive_consent = true;
    }
'''

if NEW1 not in text:
    if OLD1 not in text:
        sys.exit("runner.rs: drive refusal block not found (upstream changed?)")
    text = text.replace(OLD1, NEW1, 1)
if NEW2 not in text:
    if OLD2 not in text:
        sys.exit("runner.rs: cfg.mode assignment not found (upstream changed?)")
    text = text.replace(OLD2, NEW2, 1)

runner.write_text(text, encoding="utf-8", newline="\n")
print("patched", runner)
