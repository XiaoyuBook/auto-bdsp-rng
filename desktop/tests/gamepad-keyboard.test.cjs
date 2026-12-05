const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const path = require('node:path');
const { test } = require('node:test');
const { startKeyboard } = require('../src/gamepad-keyboard.cjs');

const windowsOnly = { skip: process.platform !== 'win32' };
const source = path.resolve(__dirname, '../src/gamepad-keyboard.cs');

// Exercise the same C# reducer as WM_INPUT, without injecting OS input or depending on typed keys.
function runReducer(body) {
  const script = String.raw`
    $ErrorActionPreference = 'Stop'
    Add-Type -LiteralPath $env:PAD_KEYBOARD_SOURCE -ReferencedAssemblies System.Windows.Forms
    function Expect($actual, $expected) {
      if (![object]::Equals($actual, $expected)) { throw "Expected '$expected', got '$actual'" }
    }
  ` + body;
  const run = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(script, 'utf16le').toString('base64')], {
    encoding: 'utf8', timeout: 15_000, windowsHide: true, env: { ...process.env, PAD_KEYBOARD_SOURCE: source },
  });
  assert.ifError(run.error);
  assert.equal(run.status, 0, run.stderr || run.stdout);
}

test('raw key changes preserve both edges of a tap, ignore repeat and retain physical Escape across chords', windowsOnly, () => {
  runReducer(String.raw`
    $s = [PadKeyboardState]::new([string[]]@('a', 'arrowup', 'escape', 'ctrl+escape', 'escape-held'))
    Expect ($s.Initial({param($key) $key -eq 65})) '0'
    Expect ($s.Change(65, 0, 0)) $null
    Expect ($s.Change(65, 0, 1)) ''
    Expect ($s.Change(65, 0, 0)) '0'
    Expect ($s.Change(65, 0, 1)) ''
    Expect ($s.Change(66, 0, 0)) $null
    Expect ($s.Change(66, 0, 1)) $null
    Expect ($s.Change(38, 0, 0)) '1'
    Expect ($s.Change(27, 0, 0)) '1,2,4'
    Expect ($s.Change(27, 0, 0)) $null
    Expect ($s.Change(17, 0, 0)) '3,4'  # left Ctrl
    Expect ($s.Change(17, 0, 2)) $null  # right Ctrl also held
    Expect ($s.Change(17, 0, 1)) $null
    Expect ($s.Change(18, 0, 2)) '4'    # AltGr suppresses shortcuts
    Expect ($s.Change(18, 0, 3)) '3,4'
    Expect ($s.Change(17, 0, 3)) '1,2,4'
    Expect ($s.Change(91, 0, 0)) '4'
    Expect ($s.Change(91, 0, 1)) '1,2,4'
    Expect ($s.Change(16, 0x2a, 0)) '1,4'
    Expect ($s.Change(16, 0x36, 0)) $null
    Expect ($s.Change(16, 0x2a, 1)) $null
    Expect ($s.Change(16, 0x36, 1)) '1,2,4'
    Expect ($s.Change(27, 0, 1)) '1'
    Expect ($s.Change(38, 0, 1)) ''
  `);
});

test('named keys work with Shift, and punctuation follows the active Windows layout', windowsOnly, () => {
  runReducer(String.raw`
    $names = @('arrowup','arrowdown','arrowleft','arrowright','pageup','pagedown','end','home','enter','backspace','delete','insert','f1','f12',' ','a')
    $codes = @(38,40,37,39,33,34,35,36,13,8,46,45,112,123,32,65)
    $s = [PadKeyboardState]::new([string[]]$names)
    Expect ($s.Initial({$false})) ''
    Expect ($s.Change(16, 0x2a, 0)) $null
    for ($i = 0; $i -lt $names.Length; ++$i) {
      Expect ($s.Change($codes[$i], 0, 0)) ([string]$i)
      Expect ($s.Change($codes[$i], 0, 1)) ''
    }
    Add-Type -MemberDefinition '[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern short VkKeyScan(char key);' -Name Layout -Namespace PadTest
    foreach ($symbol in @('1', '!', ';', ':', '/', '?', '-', '_')) {
      $code = [PadTest.Layout]::VkKeyScan([char]$symbol)
      if ($code -lt 0 -or ($code -band 0xfe00)) { continue } # unmapped or requires Ctrl/Alt
      $shift = ($code -band 0x100) -ne 0
      $vk = $code -band 0xff
      $s = [PadKeyboardState]::new([string[]]@($symbol))
      Expect ($s.Initial({$false})) ''
      Expect ($s.Change(16, 0x2a, 0)) $null
      $shifted = $s.Change($vk, 0, 0)
      $plain = $s.Change(16, 0x2a, 1)
      if ($shift) { Expect $shifted '0'; Expect $plain '' } else { Expect $shifted $null; Expect $plain '0' }
    }
  `);
});

test('Windows listener emits its initial empty snapshot and can be stopped twice', windowsOnly, async t => {
  const ready = Promise.withResolvers();
  const stop = startKeyboard([], ready.resolve, ready.reject);
  t.after(stop);
  const timeout = setTimeout(() => ready.reject(new Error('No initial keyboard snapshot received')), 15_000);
  t.after(() => clearTimeout(timeout));
  assert.deepEqual(await ready.promise, new Set());
  stop();
});
