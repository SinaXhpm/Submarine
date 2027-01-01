#!/usr/bin/env node
// Runs a test program built by `cargo test` on Windows.
//
// Parts of Tauri need version 6 of Windows' Common Controls, which a program
// asks for in its manifest. tauri-build gives the app one, but not the tests:
// built with MSVC they stop before the first test, with
// STATUS_ENTRYPOINT_NOT_FOUND (0xc0000139). Here they get the manifest as a
// file beside the program. Cargo runs its programs through this with (one
// line, and a path without spaces):
//
//   set CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER=node C:/path/to/scripts/windows-test-runner.mjs
//   cargo test --lib
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, utimesSync, writeFileSync } from "node:fs";

const MANIFEST = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
`;

const [program, ...args] = process.argv.slice(2);
if (!program) {
  console.error("usage: windows-test-runner.mjs <program> [arguments]");
  process.exit(2);
}

const file = `${program}.manifest`;
if (!existsSync(file) || readFileSync(file, "utf8") !== MANIFEST) {
  writeFileSync(file, MANIFEST);
  // Windows remembers that a program had no manifest, by its path and time.
  const now = new Date();
  utimesSync(program, now, now);
}

const { status, error } = spawnSync(program, args, { stdio: "inherit" });
if (error) console.error(`${program}: ${error.message}`);
process.exit(status ?? 1);
