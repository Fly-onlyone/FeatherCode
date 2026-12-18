#requires -Version 7.0
<#
.SYNOPSIS
  Measures cold start, idle memory and typing latency of an editor build and writes
  median/min/max per metric to a JSON file.

.EXAMPLE
  pwsh -File script\feather\bench.ps1 -BuildDir D:\FastIdea\target\feather-bench\stock-bin -ExeName zed.exe -Label stock -OutFile D:\FastIdea\script\feather\baseline-stock.json
  pwsh -File script\feather\bench.ps1 -BuildDir D:\FastIdea\target\release -ExeName feathercode.exe -Label feather -OutFile D:\FastIdea\target\feather-bench\feather.json -Baseline D:\FastIdea\script\feather\baseline-stock.json

.NOTES
  No focus is taken and the mouse is never touched: the build is started with
  CreateProcess on a private desktop (STARTUPINFO.lpDesktop), so its window never appears
  on the user's desktop, and typing is delivered with PostMessage(WM_CHAR). The editor's own
  activate() (crates/gpui_windows window.rs, SetForegroundWindow plus an injected Alt tap)
  therefore acts on the private desktop. The result reports whether the user's foreground
  window ever belonged to the build.

  Window ready = a visible, unowned top-level window of class "Zed::Window"
  (crates/gpui_windows/src/window.rs WINDOW_CLASS_NAME) that belongs to a process whose image
  lies inside BuildDir (or a child of one), whose PrintWindow capture is not uniform
  (it has painted content). Start time is taken just before the launch.

  Processes are found by image path inside BuildDir plus their descendants, never by
  the launched PID, because Zed's single instance logic can hand off and exit.

  Typing latency = PostMessage(WM_CHAR) until a PrintWindow capture differs from the
  previous stable frame. The floor is one capture period (reported as capture_period_ms).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BuildDir,
    [Parameter(Mandatory)][string]$ExeName,
    [Parameter(Mandatory)][string]$Label,
    [string]$OutFile,
    [int]$Runs = 5,
    [int]$SettleSeconds = 10,
    [int]$Keystrokes = 20,
    [string]$WorkDir = 'D:\FastIdea\target\feather-bench\work',
    [string]$Baseline,
    [double]$TolerancePercent = 10
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$BuildDir = (Resolve-Path -LiteralPath $BuildDir).Path.TrimEnd('\')
$Exe = Join-Path $BuildDir $ExeName
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { throw "Exe not found: $Exe" }
if (-not $OutFile) { $OutFile = Join-Path (Split-Path -Parent $BuildDir) "$Label.json" }

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

public static class FB
{
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] struct BITMAPINFOHEADER {
        public uint biSize; public int biWidth, biHeight; public ushort biPlanes, biBitCount;
        public uint biCompression, biSizeImage; public int biXPels, biYPels; public uint biClrUsed, biClrImportant; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct PROCESSENTRY32 {
        public uint dwSize, cntUsage, th32ProcessID; public UIntPtr th32DefaultHeapID;
        public uint th32ModuleID, cntThreads, th32ParentProcessID; public int pcPriClassBase; public uint dwFlags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string szExeFile; }

    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr h, StringBuilder sb, int max);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr h);
    [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr h, IntPtr dc);
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleBitmap(IntPtr dc, int w, int h);
    [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr dc, IntPtr o);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr o);
    [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern int GetDIBits(IntPtr dc, IntPtr bmp, uint start, uint lines, byte[] bits, ref BITMAPINFOHEADER bi, uint usage);
    [DllImport("kernel32.dll")] static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool Process32FirstW(IntPtr s, ref PROCESSENTRY32 e);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool Process32NextW(IntPtr s, ref PROCESSENTRY32 e);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern bool QueryFullProcessImageNameW(IntPtr h, uint flags, StringBuilder sb, ref uint size);

    static FB() { SetProcessDPIAware(); }

    public static double LastCapturePeriodMs;
    public static bool ForegroundWasBuild;

    static string ImagePath(uint pid)
    {
        IntPtr h = OpenProcess(0x1000, false, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if (h == IntPtr.Zero) return null;
        try {
            var sb = new StringBuilder(1024); uint size = 1024;
            return QueryFullProcessImageNameW(h, 0, sb, ref size) ? sb.ToString() : null;
        } finally { CloseHandle(h); }
    }

    // All processes whose image is inside dir, plus every descendant of those.
    public static uint[] BuildProcesses(string dir)
    {
        var parent = new Dictionary<uint, uint>();
        IntPtr snap = CreateToolhelp32Snapshot(2, 0);
        if (snap == IntPtr.Zero || snap == new IntPtr(-1)) return new uint[0];
        var e = new PROCESSENTRY32(); e.dwSize = (uint)Marshal.SizeOf(typeof(PROCESSENTRY32));
        bool ok = Process32FirstW(snap, ref e);
        while (ok) { parent[e.th32ProcessID] = e.th32ParentProcessID; ok = Process32NextW(snap, ref e); }
        CloseHandle(snap);
        string prefix = dir.TrimEnd('\\') + "\\";
        var found = new HashSet<uint>();
        foreach (var kv in parent) {
            string p = ImagePath(kv.Key);
            if (p != null && p.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) found.Add(kv.Key);
        }
        bool grew = true;
        while (grew) {
            grew = false;
            foreach (var kv in parent)
                if (!found.Contains(kv.Key) && kv.Key != kv.Value && found.Contains(kv.Value)) { found.Add(kv.Key); grew = true; }
        }
        var arr = new uint[found.Count]; found.CopyTo(arr); return arr;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct STARTUPINFO {
        public int cb; public string lpReserved, lpDesktop, lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError; }
    [StructLayout(LayoutKind.Sequential)] struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public uint dwProcessId, dwThreadId; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CreateDesktopW(string name, string dev, IntPtr mode, uint flags, uint access, IntPtr sa);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr d);
    [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr d, EnumProc p, IntPtr l);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);

    // The build runs on a private desktop: it cannot show a window, take focus or receive
    // injected input on the user's desktop.
    public static IntPtr CreateBenchDesktop(string name) { return CreateDesktopW(name, null, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero); }
    public static void DestroyBenchDesktop(IntPtr d) { CloseDesktop(d); }

    public static uint LaunchOnDesktop(string exe, string commandLine, string cwd, string desktopName)
    {
        var si = new STARTUPINFO(); si.cb = Marshal.SizeOf(typeof(STARTUPINFO)); si.lpDesktop = "winsta0\\" + desktopName;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(exe, new StringBuilder(commandLine), IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, cwd, ref si, out pi))
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }

    public static IntPtr FindZedWindow(uint[] pids, IntPtr desktop)
    {
        var set = new HashSet<uint>(pids);
        IntPtr best = IntPtr.Zero; long bestArea = 0;
        EnumDesktopWindows(desktop, (h, l) => {
            uint pid; GetWindowThreadProcessId(h, out pid);
            if (!set.Contains(pid) || !IsWindowVisible(h) || GetWindow(h, 4) != IntPtr.Zero) return true;
            var sb = new StringBuilder(64); GetClassNameW(h, sb, 64);
            if (sb.ToString() != "Zed::Window") return true;
            RECT r; if (!GetWindowRect(h, out r)) return true;
            long a = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
            if (a > bestArea) { bestArea = a; best = h; }
            return true;
        }, IntPtr.Zero);
        return best;
    }

    public static void NoteForeground(uint[] pids)
    {
        uint pid; GetWindowThreadProcessId(GetForegroundWindow(), out pid);
        if (Array.IndexOf(pids, pid) >= 0) ForegroundWasBuild = true;
    }

    // Reusable capture surface for one window.
    public class Grabber : IDisposable
    {
        IntPtr hwnd, sdc, mdc, bmp, old; int w, h; BITMAPINFOHEADER bi;
        public byte[] Buf;
        public Grabber(IntPtr hwnd)
        {
            this.hwnd = hwnd;
            RECT cr; GetClientRect(hwnd, out cr);
            w = cr.Right - cr.Left; h = cr.Bottom - cr.Top;
            if (w <= 0 || h <= 0) throw new InvalidOperationException("empty client area");
            sdc = GetDC(IntPtr.Zero); mdc = CreateCompatibleDC(sdc); bmp = CreateCompatibleBitmap(sdc, w, h);
            old = SelectObject(mdc, bmp);
            bi = new BITMAPINFOHEADER();
            bi.biSize = (uint)Marshal.SizeOf(typeof(BITMAPINFOHEADER)); bi.biWidth = w; bi.biHeight = -h;
            bi.biPlanes = 1; bi.biBitCount = 32;
            Buf = new byte[w * h * 4];
        }
        // PW_CLIENTONLY | PW_RENDERFULLCONTENT
        public bool Grab()
        {
            if (!PrintWindow(hwnd, mdc, 3)) return false;
            GetDIBits(mdc, bmp, 0, (uint)h, Buf, ref bi, 0);
            return true;
        }
        public bool IsUniform()
        {
            int first = BitConverter.ToInt32(Buf, 0);
            for (int i = 4; i + 4 <= Buf.Length; i += 4 * 97)
                if (BitConverter.ToInt32(Buf, i) != first) return false;
            return true;
        }
        public void Dispose()
        {
            SelectObject(mdc, old); DeleteObject(bmp); DeleteDC(mdc); ReleaseDC(IntPtr.Zero, sdc);
        }
    }

    // Posts one character and returns ms until the captured frame changes; -1 timeout, -2 capture failure.
    public static double TypeAndMeasure(IntPtr hwnd, Grabber g, char c, int timeoutMs)
    {
        var prev = new byte[g.Buf.Length];
        if (!g.Grab()) return -2;
        Buffer.BlockCopy(g.Buf, 0, prev, 0, prev.Length);
        for (int i = 0; i < 20; i++) { // wait for a stable frame
            System.Threading.Thread.Sleep(40);
            if (!g.Grab()) return -2;
            if (new ReadOnlySpan<byte>(prev).SequenceEqual(g.Buf)) break;
            Buffer.BlockCopy(g.Buf, 0, prev, 0, prev.Length);
        }
        var sw = Stopwatch.StartNew();
        if (!PostMessageW(hwnd, 0x0102, (IntPtr)c, (IntPtr)1)) return -2; // WM_CHAR
        long loops = 0;
        while (sw.Elapsed.TotalMilliseconds < timeoutMs) {
            if (!g.Grab()) return -2;
            loops++;
            if (!new ReadOnlySpan<byte>(prev).SequenceEqual(g.Buf)) {
                double ms = sw.Elapsed.TotalMilliseconds;
                LastCapturePeriodMs = ms / loops; return ms;
            }
        }
        LastCapturePeriodMs = sw.Elapsed.TotalMilliseconds / Math.Max(1, loops);
        return -1;
    }
}
'@

function Get-Median([double[]]$Values) {
    if (-not $Values -or $Values.Count -eq 0) { return $null }
    $sorted = $Values | Sort-Object
    $count = $sorted.Count
    if ($count % 2) { return [double]$sorted[($count - 1) / 2] }
    return ([double]$sorted[$count / 2 - 1] + [double]$sorted[$count / 2]) / 2
}
function Get-Summary([double[]]$Values, [int]$Digits = 1) {
    if (-not $Values -or $Values.Count -eq 0) { return $null }
    $m = $Values | Measure-Object -Minimum -Maximum
    [ordered]@{
        median = [Math]::Round((Get-Median $Values), $Digits)
        min = [Math]::Round($m.Minimum, $Digits)
        max = [Math]::Round($m.Maximum, $Digits)
        runs = @($Values | ForEach-Object { [Math]::Round($_, $Digits) })
    }
}

$script:started = [System.Collections.Generic.HashSet[int]]::new()
function Stop-Build {
    # Only processes found under BuildDir (and their descendants), by id.
    for ($attempt = 0; $attempt -lt 20; $attempt++) {
        $pids = [FB]::BuildProcesses($BuildDir)
        foreach ($p in $pids) { [void]$script:started.Add([int]$p) }
        if ($pids.Count -eq 0) { return }
        foreach ($p in $pids) { Stop-Process -Id $p -Force -ErrorAction SilentlyContinue }
        Start-Sleep -Milliseconds 300
    }
}

if ([FB]::BuildProcesses($BuildDir).Count -gt 0) { throw "Processes from $BuildDir are already running; close them first." }

$freeRamMb = [Math]::Round((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB)
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$project = Join-Path $WorkDir 'project'
$scratch = Join-Path $project 'scratch.txt'
New-Item -ItemType Directory -Force -Path $project | Out-Null
Set-Content -LiteralPath $scratch -Value "feather bench scratch file`n" -Encoding utf8

$startup = [System.Collections.Generic.List[double]]::new()
$privateMb = [System.Collections.Generic.List[double]]::new()
$workingMb = [System.Collections.Generic.List[double]]::new()
$procCounts = [System.Collections.Generic.List[double]]::new()
$typingMedians = [System.Collections.Generic.List[double]]::new()
$typingAll = [System.Collections.Generic.List[double]]::new()
$periods = [System.Collections.Generic.List[double]]::new()
$typingMisses = 0
$typingNote = $null
$failures = 0

$desktopName = "feather-bench-$PID"
$desktop = [FB]::CreateBenchDesktop($desktopName)
if ($desktop -eq [IntPtr]::Zero) { throw 'could not create the private desktop' }
try {
    for ($run = 1; $run -le $Runs; $run++) {
        $dataDir = Join-Path $WorkDir "profile-$run"
        if (Test-Path -LiteralPath $dataDir) { Remove-Item -LiteralPath $dataDir -Recurse -Force }
        $configDir = Join-Path $dataDir 'config'
        New-Item -ItemType Directory -Force -Path $configDir | Out-Null
        @'
{
  "session": { "trust_all_worktrees": true },
  "auto_update": false,
  "telemetry": { "diagnostics": false, "metrics": false },
  "cursor_blink": false
}
'@ | Set-Content -LiteralPath (Join-Path $configDir 'settings.json') -Encoding utf8

        $commandLine = '"{0}" --user-data-dir "{1}" "{2}" "{3}"' -f $Exe, $dataDir, $project, $scratch
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $launchedId = [FB]::LaunchOnDesktop($Exe, $commandLine, $BuildDir, $desktopName)
        [void]$script:started.Add([int]$launchedId)

        $hwnd = [IntPtr]::Zero; $grab = $null; $readyMs = $null; $windowMs = $null
        while ($sw.Elapsed.TotalSeconds -lt 90) {
            $pids = [FB]::BuildProcesses($BuildDir)
            [FB]::NoteForeground($pids)
            if ($pids.Count -gt 0) {
                if ($hwnd -eq [IntPtr]::Zero) {
                    $hwnd = [FB]::FindZedWindow($pids, $desktop)
                    if ($hwnd -ne [IntPtr]::Zero) { $windowMs = $sw.Elapsed.TotalMilliseconds }
                }
                if ($hwnd -ne [IntPtr]::Zero) {
                    if (-not $grab) { try { $grab = [FB+Grabber]::new($hwnd) } catch { $grab = $null } }
                    if ($grab -and $grab.Grab() -and -not $grab.IsUniform()) { $readyMs = $sw.Elapsed.TotalMilliseconds; break }
                }
            }
            Start-Sleep -Milliseconds 10
        }
        if ($null -eq $readyMs) {
            Write-Warning "run ${run}: window not ready within 90 s"
            $failures++
            if ($grab) { $grab.Dispose() }
            Stop-Build
            continue
        }
        $startup.Add($readyMs)
        Write-Host ("[run {0}/{1}] startup_ms = {2:N0} (window created at {3:N0})" -f $run, $Runs, $readyMs, $windowMs)

        Start-Sleep -Seconds $SettleSeconds
        $pids = [FB]::BuildProcesses($BuildDir)
        [FB]::NoteForeground($pids)
        $private = 0.0; $working = 0.0
        foreach ($p in $pids) {
            try {
                $proc = [System.Diagnostics.Process]::GetProcessById([int]$p)
                $private += $proc.PrivateMemorySize64; $working += $proc.WorkingSet64
            } catch { Write-Verbose "pid $p gone" }
        }
        $privateMb.Add($private / 1MB); $workingMb.Add($working / 1MB); $procCounts.Add($pids.Count)
        Write-Host ("[run {0}/{1}] idle private={2:N0} MB working_set={3:N0} MB processes={4}" -f $run, $Runs, ($private / 1MB), ($working / 1MB), $pids.Count)

        # typing
        $samples = [System.Collections.Generic.List[double]]::new(); $misses = 0
        $hwnd = [FB]::FindZedWindow($pids, $desktop)
        if ($hwnd -eq [IntPtr]::Zero) { $typingNote = 'window gone before typing' }
        else {
            if ($grab) { $grab.Dispose() }
            $grab = [FB+Grabber]::new($hwnd)
            for ($k = 0; $k -lt $Keystrokes; $k++) {
                $ms = [FB]::TypeAndMeasure($hwnd, $grab, [char](97 + ($k % 26)), 1000)
                if ($ms -eq -2) { $typingNote = 'frame capture failed'; break }
                if ($ms -lt 0) { $misses++ } else { $samples.Add($ms) }
                $periods.Add([FB]::LastCapturePeriodMs)
                Start-Sleep -Milliseconds 100
            }
        }
        $typingMisses += $misses
        if ($samples.Count -gt 0) {
            $typingMedians.Add((Get-Median $samples.ToArray()))
            foreach ($s in $samples) { $typingAll.Add($s) }
        }
        Write-Host ("[run {0}/{1}] typing samples={2} misses={3} median={4}" -f $run, $Runs, $samples.Count, $misses, $(if ($samples.Count) { [Math]::Round((Get-Median $samples.ToArray()), 1) } else { 'n/a' }))
        if ($grab) { $grab.Dispose(); $grab = $null }
        Stop-Build
        Start-Sleep -Milliseconds 500
    }
}
finally {
    Stop-Build
    [FB]::DestroyBenchDesktop($desktop)
    if (Test-Path -LiteralPath $WorkDir) { Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue }
}

$typing = $null
if ($typingAll.Count -gt 0) {
    $typing = [ordered]@{
        per_run_median = Get-Summary $typingMedians.ToArray() 1
        all_keystrokes = Get-Summary $typingAll.ToArray() 1
        capture_period_ms = [Math]::Round((Get-Median $periods.ToArray()), 1)
        misses = $typingMisses
    }
    $typing.all_keystrokes.Remove('runs')
}
$result = [ordered]@{
    label = $Label
    exe = $Exe
    exe_size_bytes = (Get-Item -LiteralPath $Exe).Length
    date = (Get-Date).ToString('o')
    machine = [ordered]@{
        cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1).Name.Trim()
        ram_total_gb = [Math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
        free_ram_mb_at_start = $freeRamMb
    }
    settings = [ordered]@{ repetitions = $Runs; failed_runs = $failures; settle_seconds = $SettleSeconds; keystrokes_per_run = $Keystrokes; profile = 'fresh per run, trust_all_worktrees, cursor_blink off, auto_update off' }
    window_ready = 'visible unowned Zed::Window of a process under the build folder, PrintWindow capture not uniform'
    foreground_ever_taken_by_build = [bool][FB]::ForegroundWasBuild
    startup_ms = Get-Summary $startup.ToArray() 0
    idle_private_mb = Get-Summary $privateMb.ToArray() 0
    idle_working_set_mb = Get-Summary $workingMb.ToArray() 0
    process_count = Get-Summary $procCounts.ToArray() 0
    typing_latency_ms = $typing
    typing_note = $typingNote
}
$result | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $OutFile -Encoding utf8
Write-Host "result: $OutFile"

$exitCode = 0
if ($Baseline) {
    $base = Get-Content -LiteralPath $Baseline -Raw | ConvertFrom-Json
    $pairs = @(
        @('startup_ms', $result.startup_ms.median, $base.startup_ms.median),
        @('idle_private_mb', $result.idle_private_mb.median, $base.idle_private_mb.median),
        @('typing_ms', $(if ($typing) { $typing.per_run_median.median } else { $null }), $(if ($base.typing_latency_ms) { $base.typing_latency_ms.per_run_median.median } else { $null }))
    )
    foreach ($pair in $pairs) {
        $name, $cur, $ref = $pair
        if ($null -eq $cur -or $null -eq $ref -or $ref -eq 0) { Write-Host "$name not comparable"; $exitCode = [Math]::Max($exitCode, 2); continue }
        $pct = ($cur - $ref) / $ref * 100
        if ($pct -gt $TolerancePercent) { $exitCode = 1 }
        Write-Host ('{0,-18} cur={1} base={2} diff={3:N1}%' -f $name, $cur, $ref, $pct)
    }
}
exit $exitCode
