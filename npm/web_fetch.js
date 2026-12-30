#!/usr/bin/env node
// Runs the web_fetch binary that npm installed for this platform.
const { spawnSync } = require('node:child_process');

const platform = `${process.platform}-${process.arch}`;
let binary;
try {
  binary = require.resolve(`@elmyx-labs/elmee-web-tools-${platform}/web_fetch`);
} catch {
  console.error(`web_fetch: no prebuilt binary for ${platform}; see https://github.com/elmyx-labs/elmee-web-tools#install`);
  process.exit(1);
}
const run = spawnSync(binary, process.argv.slice(2), { stdio: 'inherit' });
if (run.error) throw run.error;
if (run.signal) process.kill(process.pid, run.signal);
process.exit(run.status ?? 1);
