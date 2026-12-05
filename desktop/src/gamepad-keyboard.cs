using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

// State exists only for the configured virtual keys and the modifiers needed to interpret them.
public sealed class PadKeyboardState {
    enum Match { AnyShift, Unshifted, Shifted, Escape, ControlEscape, EscapeHeld }
    struct Binding {
        public int Key;
        public Match Mode;
        public Binding(int key, Match mode) { Key = key; Mode = mode; }
    }
    const int Escape = 0x1b, LeftShift = 0xa0, RightShift = 0xa1, LeftCtrl = 0xa2, RightCtrl = 0xa3,
        LeftAlt = 0xa4, RightAlt = 0xa5, LeftWin = 0x5b, RightWin = 0x5c;
    readonly Binding[] bindings;
    readonly Dictionary<int, bool> down = new Dictionary<int, bool>();
    string last;

    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern short VkKeyScan(char key);
    static Binding Resolve(string key) {
        switch (key) {
            case "escape": return new Binding(Escape, Match.Escape);
            case "ctrl+escape": return new Binding(Escape, Match.ControlEscape);
            case "escape-held": return new Binding(Escape, Match.EscapeHeld);
        }
        Keys named;
        string name = key.StartsWith("arrow", StringComparison.Ordinal) ? key.Substring(5) : key;
        if (key == "backspace") name = "Back";
        if (key.Length > 1 && Enum.TryParse(name, true, out named)) return new Binding((int)named, Match.AnyShift);
        if (key.Length != 1) return new Binding(-1, Match.AnyShift);
        char character = key[0];
        if (character >= 'a' && character <= 'z') return new Binding(char.ToUpperInvariant(character), Match.AnyShift);
        if (character == ' ') return new Binding((int)Keys.Space, Match.AnyShift);
        // Two characters can share a key (1/!, ;/:). Match the layout's Shift requirement exactly.
        int mapped = VkKeyScan(character);
        if (mapped < 0 || (mapped & ~0x1ff) != 0) return new Binding(-1, Match.AnyShift);
        return new Binding(mapped & 0xff, (mapped & 0x100) == 0 ? Match.Unshifted : Match.Shifted);
    }

    public PadKeyboardState(string[] keys) {
        bindings = Array.ConvertAll(keys, Resolve);
        foreach (int modifier in new[] { LeftShift, RightShift, LeftCtrl, RightCtrl, LeftAlt, RightAlt, LeftWin, RightWin }) down[modifier] = false;
        foreach (Binding binding in bindings) if (binding.Key >= 0) down[binding.Key] = false;
    }
    public string Initial(Func<int, bool> isDown) {
        foreach (int key in new List<int>(down.Keys)) down[key] = isDown(key);
        return last = Snapshot();
    }
    public string Change(int key, int scanCode, int flags) {
        // RAWKEYBOARD gives generic modifier VKeys. Track both sides so releasing one keeps the other held.
        switch (key) {
            case 0x10: key = (scanCode & 0xff) == 0x36 ? RightShift : LeftShift; break;
            case 0x11: key = (flags & 2) != 0 ? RightCtrl : LeftCtrl; break;
            case 0x12: key = (flags & 2) != 0 ? RightAlt : LeftAlt; break;
        }
        bool wasDown, pressed = (flags & 1) == 0; // RI_KEY_BREAK
        if (!down.TryGetValue(key, out wasDown) || wasDown == pressed) return null;
        down[key] = pressed;
        string next = Snapshot();
        if (next == last) return null;
        return last = next;
    }
    string Snapshot() {
        bool shift = down[LeftShift] || down[RightShift], ctrl = down[LeftCtrl] || down[RightCtrl];
        bool other = down[LeftAlt] || down[RightAlt] || down[LeftWin] || down[RightWin];
        var indices = new List<string>();
        for (int i = 0; i < bindings.Length; ++i) {
            Binding bind = bindings[i];
            if (bind.Key < 0 || !down[bind.Key]) continue;
            bool matches;
            switch (bind.Mode) {
                case Match.EscapeHeld:    matches = true; break;
                case Match.ControlEscape: matches = ctrl && !other && !shift; break;
                case Match.Escape:
                case Match.Unshifted:     matches = !ctrl && !other && !shift; break;
                case Match.Shifted:       matches = !ctrl && !other && shift; break;
                default:                  matches = !ctrl && !other; break;
            }
            if (matches) indices.Add(i.ToString(CultureInfo.InvariantCulture));
        }
        return string.Join(",", indices);
    }
}

public sealed class PadKeyboardWindow : NativeWindow {
    const int WM_INPUT = 0xff, WM_CLOSE = 0x10;
    const uint RIDEV_INPUTSINK = 0x100, RID_INPUT = 0x10000003, RIM_TYPEKEYBOARD = 1;
    [StructLayout(LayoutKind.Sequential)] struct RawDevice { public ushort Page, Usage; public uint Flags; public IntPtr Target; }
    [StructLayout(LayoutKind.Sequential)] struct RawHeader { public uint Type, Size; public IntPtr Device, WParam; }
    [StructLayout(LayoutKind.Sequential)] struct RawKey {
        public RawHeader Header;
        public ushort Scan, Flags, Reserved, Key;
        public uint Message, Extra;
    }
    static readonly uint HeaderSize = (uint)Marshal.SizeOf(typeof(RawHeader)), KeySize = (uint)Marshal.SizeOf(typeof(RawKey));
    // RAWINPUT's union can include RAWMOUSE-sized padding even for a keyboard packet.
    static readonly uint BufferSize = HeaderSize + 24;
    [DllImport("user32.dll", SetLastError = true)] static extern bool RegisterRawInputDevices(ref RawDevice device, uint count, uint size);
    [DllImport("user32.dll", SetLastError = true)] static extern uint GetRawInputData(IntPtr input, uint command, IntPtr data, ref uint size, uint headerSize);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr target, uint message, IntPtr wParam, IntPtr lParam);
    readonly PadKeyboardState state;
    IntPtr buffer;
    Exception failure;

    PadKeyboardWindow(string[] keys) { state = new PadKeyboardState(keys); }
    public static void Listen(string[] keys) {
        var window = new PadKeyboardWindow(keys);
        window.CreateHandle(new CreateParams { Parent = new IntPtr(-3) }); // HWND_MESSAGE: never visible or focused
        try {
            window.buffer = Marshal.AllocHGlobal((int)BufferSize);
            var device = new RawDevice { Page = 1, Usage = 6, Flags = RIDEV_INPUTSINK, Target = window.Handle };
            if (!RegisterRawInputDevices(ref device, 1, (uint)Marshal.SizeOf(typeof(RawDevice)))) throw new Win32Exception();
            IntPtr handle = window.Handle;
            var parentPipe = new Thread(delegate() {
                // stdin closes on parent exit, even if the keyboard is idle. Post back to the UI thread.
                try { Console.In.Read(); }
                catch (System.IO.IOException) { /* A broken pipe has the same lifetime as EOF. */ }
                finally { PostMessage(handle, WM_CLOSE, IntPtr.Zero, IntPtr.Zero); }
            }) { IsBackground = true };
            parentPipe.Start();
            // Register before seeding so later make/break events are already queued for this window.
            Console.WriteLine(window.state.Initial(key => GetAsyncKeyState(key) < 0));
            Application.Run();
            if (window.failure != null) throw window.failure;
        } finally {
            window.DestroyHandle();
            Marshal.FreeHGlobal(window.buffer);
        }
    }
    protected override void WndProc(ref Message message) {
        if (message.Msg == WM_CLOSE) { Application.ExitThread(); return; }
        if (message.Msg == WM_INPUT && failure == null) {
            try {
                uint size = BufferSize;
                uint copied = GetRawInputData(message.LParam, RID_INPUT, buffer, ref size, HeaderSize);
                if (copied == uint.MaxValue) throw new Win32Exception();
                if (copied >= KeySize) {
                    RawKey key = Marshal.PtrToStructure<RawKey>(buffer);
                    string sample = key.Header.Type == RIM_TYPEKEYBOARD ? state.Change(key.Key, key.Scan, key.Flags) : null;
                    if (sample != null) Console.WriteLine(sample);
                }
            } catch (Exception error) { failure = error; Application.ExitThread(); }
        }
        // Default processing also releases foreground WM_INPUT resources. System shortcuts pass through.
        base.WndProc(ref message);
    }
}
