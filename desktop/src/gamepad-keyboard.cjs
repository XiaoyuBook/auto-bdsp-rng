const { spawn } = require('node:child_process');
const path = require('node:path');
const readline = require('node:readline');

// Only trusted helper code goes into the command. Paths and key names travel as data on stdin.
const START = String.raw`
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
$config = ConvertFrom-Json -InputObject ([Console]::ReadLine())
Add-Type -LiteralPath $config.source -ReferencedAssemblies System.Windows.Forms
[PadKeyboardWindow]::Listen([string[]]$config.keys)
`;

function startKeyboard(keys, onSample, onError) {
  const child = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(START, 'utf16le').toString('base64')], {
    windowsHide: true,
    stdio: ['pipe', 'pipe', 'ignore'],
  });
  let stopped = false;
  const lines = readline.createInterface({ input: child.stdout, crlfDelay: Infinity });
  lines.on('line', line => {
    if (!stopped && (line === '' || /^\d+(,\d+)*$/.test(line))) {
      onSample(new Set(line === '' ? [] : line.split(',').map(index => keys[Number(index)]).filter(key => key !== undefined)));
    }
  });
  function stop() {
    if (stopped) return;
    stopped = true;
    lines.close();
    child.stdin.destroy();
    if (child.pid && child.exitCode === null) child.kill();
  }
  function fail(error) {
    if (stopped) return;
    stop();
    onError(error);
  }
  child.once('error', fail);
  child.once('close', () => fail(new Error('后台键盘控制已停止。')));
  child.stdin.on('error', fail);
  // Leaving this pipe open ties the listener's lifetime to the Electron main process.
  child.stdin.write(JSON.stringify({ source: path.join(__dirname, 'gamepad-keyboard.cs'), keys }) + '\n');
  return stop;
}

module.exports = { startKeyboard };
