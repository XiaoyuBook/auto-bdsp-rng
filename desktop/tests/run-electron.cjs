const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const desktop = path.resolve(__dirname, '..');
const temporary = path.join(desktop, '.test-output');
const executable = process.env.AUTO_BDSP_ELECTRON_EXE || require('electron');
const script = path.join(__dirname, 'electron-e2e.cjs');
fs.mkdirSync(temporary, { recursive: true });

const automation = ['--test-devices', '--test-automation'];
const starter = ['--test-starter-delay'];
const scenarios = process.argv.includes('--automation-only') ? [automation]
  : process.argv.includes('--devices-only') ? [['--test-devices']]
    : process.argv.includes('--starter-only') ? [starter]
      : [[], ['--missing-runtime'], ['--test-devices'], automation, starter];
for (const switches of scenarios) {
  const missingRuntime = switches.includes('--missing-runtime');
  const profile = fs.mkdtempSync(path.join(temporary, 'profile-'));
  try {
    const env = { ...process.env, AUTO_BDSP_TEST_DIRECTORY: profile };
    if (missingRuntime) env.AUTO_POKE_RUNTIME = path.join(profile, 'missing', 'poke-runtime.exe');
    if (env.ELECTRON_RUN_AS_NODE) throw new Error('请去掉 ELECTRON_RUN_AS_NODE 后从桌面会话运行测试。');
    const result = spawnSync(executable, [script, ...switches], { env, cwd: desktop, stdio: 'inherit', timeout: 95_000 });
    if (result.error) throw result.error;
    if (result.status !== 0) {
      process.exitCode = result.status || 1;
      break;
    }
  } finally {
    fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 25 });
  }
}
