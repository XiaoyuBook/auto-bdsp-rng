const { spawn } = require('node:child_process');
const readline = require('node:readline');

const SPECIAL_KEYS = {
  ' ': 0x20, backspace: 0x08, enter: 0x0d, pageup: 0x21, pagedown: 0x22,
  end: 0x23, home: 0x24, arrowleft: 0x25, arrowup: 0x26, arrowright: 0x27, arrowdown: 0x28,
  insert: 0x2d, delete: 0x2e,
  escape: 0x1b, 'ctrl+escape': 0x1b, 'escape-held': 0x1b,
};

function keyCode(key) {
  if (/^[a-z0-9]$/.test(key)) return key.toUpperCase().charCodeAt(0);
  if (/^f(?:[1-9]|1[0-2])$/.test(key)) return 0x6f + Number(key.slice(1));
  return SPECIAL_KEYS[key] ?? -1;
}

// Snapshot only the configured keys. Modifier state suppresses normal system shortcuts.
// Bind punctuation through the current Windows keyboard layout.
const POLL = String.raw`
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
public static class PadInput {
  [DllImport("user32.dll")] public static extern short GetAsyncKeyState(int key);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern short VkKeyScan(char key);
}
'@
$config = ConvertFrom-Json -InputObject ([Console]::ReadLine())
$parentProcess = [System.Diagnostics.Process]::GetProcessById([int]$config.parent)
$keys = @($config.keys | ForEach-Object {
  if ($_.code -ge 0) { $_.code }
  else { [PadInput]::VkKeyScan([char]$_.key) }
})
while (!$parentProcess.HasExited) {
  $shift = ([PadInput]::GetAsyncKeyState(0x10) -band 0x8000) -ne 0
  $ctrl = ([PadInput]::GetAsyncKeyState(0x11) -band 0x8000) -ne 0
  $otherMod = (([PadInput]::GetAsyncKeyState(0x12) -bor [PadInput]::GetAsyncKeyState(0x5B) -bor [PadInput]::GetAsyncKeyState(0x5C)) -band 0x8000) -ne 0
  $mod = $ctrl -or $otherMod
  $escape = ([PadInput]::GetAsyncKeyState(0x1B) -band 0x8000) -ne 0
  $pressed = for ($i = 0; $i -lt $keys.Count; $i++) {
    switch ($config.keys[$i].key) {
      'escape' { if ($escape -and !$mod -and !$shift) { $i } }
      'ctrl+escape' { if ($escape -and $ctrl -and !$otherMod -and !$shift) { $i } }
      'escape-held' { if ($escape) { $i } }
      default {
        $code = $keys[$i]
        if ($code -ge 0 -and ($code -band 0x600) -eq 0 -and (!$mod) -and (($code -band 0x100) -eq 0 -or $shift) -and ([PadInput]::GetAsyncKeyState($code -band 0xFF) -band 0x8000) -ne 0) { $i }
      }
    }
  }
  [Console]::WriteLine([string]::Join(',', [string[]]@($pressed)))
  Start-Sleep -Milliseconds 30
}
`;

function startKeyboard(keys, onSample, onError) {
  const child = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(POLL, 'utf16le').toString('base64')], {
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
    child.kill();
  }
  function fail(error) {
    if (stopped) return;
    stop();
    onError(error);
  }
  child.once('error', fail);
  child.once('exit', () => fail(new Error('后台键盘控制已停止。')));
  child.stdin.on('error', fail);
  child.stdin.end(JSON.stringify({ parent: process.pid, keys: keys.map(key => ({ key, code: keyCode(key) })) }) + '\n');
  return stop;
}

module.exports = { startKeyboard };
