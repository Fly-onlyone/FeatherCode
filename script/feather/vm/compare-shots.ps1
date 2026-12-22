# Compare the screenshots of a run with those of an earlier run, and list the
# ones that changed, largest change first. Runs on the host; needs no guest.
#   pwsh scripts\vm\compare-shots.ps1 -Report report\vm-test-<date> -Previous report\vm-test-<earlier date>
#
# A reader who goes through a hundred pictures sees what each one shows, not
# what is different from the last release. This list says where to look
# first: a page that changed though nobody meant to change it is a finding
# until someone says why. It judges nothing by itself, and a picture that did
# not change can still show a defect that was there before: every picture is
# still read.
#
# Pictures are matched by name without the running number in front
# ("07-first-start.png" and "09-first-start.png" are the same picture), the
# second picture of a name with the second. Both are scaled to the same small
# size first, so a faint difference of a few pixels does not count.
param(
    # The report folder of this run (it holds screenshots\).
    [Parameter(Mandatory)][string]$Report,
    # The report folder of the run to compare with: the last full pass of the
    # previous release, on the same machine profile.
    [Parameter(Mandatory)][string]$Previous,
    # Where the list goes. Default: logs\shots-diff.md in -Report.
    [string]$Out,
    # Share of the pixels (0 to 1) that must differ clearly for a picture to
    # count as changed. Raise it for a guest with a graphics card, whose
    # animated backdrop never stands still (0.05 is the rig's own figure).
    [double]$Threshold = 0.02
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
if (-not ('VmTest.ShotDiff' -as [type])) {
    Add-Type -Namespace VmTest -Name ShotDiff -MemberDefinition @'
public static double Share(byte[] a, byte[] b, int threshold) {
    if (a == null || b == null || a.Length != b.Length || a.Length == 0) { return 1.0; }
    long differing = 0;
    for (int i = 0; i + 2 < a.Length; i += 3) {
        int d = Math.Max(Math.Abs(a[i] - b[i]), Math.Max(Math.Abs(a[i + 1] - b[i + 1]), Math.Abs(a[i + 2] - b[i + 2])));
        if (d > threshold) { differing++; }
    }
    return (double)differing / (a.Length / 3);
}
'@
}

# The pictures of a run by name: "first-start", "first-start#2" for the second.
function Get-Shots {
    param([string]$Folder)
    $shots = Join-Path $Folder "screenshots"
    if (-not (Test-Path $shots)) { throw "no screenshots folder in $Folder" }
    $seen = @{}
    $byName = [ordered]@{}
    foreach ($file in Get-ChildItem $shots -Filter "*.png" | Sort-Object Name) {
        $name = $file.BaseName -replace '^\d+-', ''
        $seen[$name] = 1 + [int]$seen[$name]
        $key = if ($seen[$name] -gt 1) { "$name#$($seen[$name])" } else { $name }
        $byName[$key] = $file
    }
    $byName
}

# A picture as bytes, three per pixel, scaled to the given size.
function Get-Pixels {
    param([string]$Path, [int]$Width, [int]$Height)
    $picture = [System.Drawing.Image]::FromFile($Path)
    try {
        $small = [System.Drawing.Bitmap]::new($Width, $Height, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        try {
            $canvas = [System.Drawing.Graphics]::FromImage($small)
            try {
                $canvas.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBilinear
                $canvas.DrawImage($picture, 0, 0, $Width, $Height)
            } finally { $canvas.Dispose() }
            $area = [System.Drawing.Rectangle]::new(0, 0, $Width, $Height)
            $data = $small.LockBits($area, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, $small.PixelFormat)
            try {
                # Row by row: a row in memory can be longer than its pixels.
                $bytes = [byte[]]::new($Width * $Height * 3)
                foreach ($row in 0..($Height - 1)) {
                    [System.Runtime.InteropServices.Marshal]::Copy([IntPtr]::Add($data.Scan0, $row * $data.Stride), $bytes, $row * $Width * 3, $Width * 3)
                }
            } finally { $small.UnlockBits($data) }
            [pscustomobject]@{ Bytes = $bytes; Size = "$($picture.Width)x$($picture.Height)" }
        } finally { $small.Dispose() }
    } finally { $picture.Dispose() }
}

$Report = (Resolve-Path $Report).Path
$Previous = (Resolve-Path $Previous).Path
if (-not $Out) { $Out = Join-Path $Report "logs\shots-diff.md" }
$now = Get-Shots $Report
$then = Get-Shots $Previous

$changed = [System.Collections.Generic.List[object]]::new()
$same = 0
foreach ($key in $now.Keys) {
    if (-not $then.Contains($key)) { continue }
    $size = [System.Drawing.Image]::FromFile($now[$key].FullName)
    try { $height = [math]::Max(1, [int][math]::Round(480 * $size.Height / $size.Width)) } finally { $size.Dispose() }
    $a = Get-Pixels -Path $now[$key].FullName -Width 480 -Height $height
    $b = Get-Pixels -Path $then[$key].FullName -Width 480 -Height $height
    $share = [VmTest.ShotDiff]::Share($a.Bytes, $b.Bytes, 24)
    if ($share -ge $Threshold -or $a.Size -ne $b.Size) {
        $changed.Add([pscustomobject]@{
                Name = $key; Share = $share; Now = $now[$key].Name; Then = $then[$key].Name
                Size = if ($a.Size -ne $b.Size) { "$($b.Size) -> $($a.Size)" } else { $a.Size }
            })
    } else { $same += 1 }
}
$new = @($now.Keys | Where-Object { -not $then.Contains($_) })
$gone = @($then.Keys | Where-Object { -not $now.Contains($_) })

$lines = @(
    "# Pictures that changed"
    ""
    "This run: ``$Report``"
    "Compared with: ``$Previous``"
    ""
    "$($changed.Count) changed, $same unchanged, $($new.Count) new, $($gone.Count) gone. A picture counts as changed when at least $([math]::Round($Threshold * 100, 1)) percent of its pixels differ clearly, or its size differs."
    ""
    "Read the changed pictures first, each beside its earlier one. A change nobody meant is a finding until it is explained. An unchanged picture can still show a defect that was there before: read those too."
    ""
    "## Changed, largest change first"
    ""
)
if ($changed.Count) {
    $lines += "| Picture | Pixels changed | This run | Earlier run | Size |"
    $lines += "|---|---|---|---|---|"
    foreach ($row in $changed | Sort-Object Share -Descending) {
        $lines += "| $($row.Name) | $([math]::Round($row.Share * 100, 1)) % | $($row.Now) | $($row.Then) | $($row.Size) |"
    }
} else { $lines += "None." }
$lines += @("", "## New in this run", "")
$lines += if ($new.Count) { $new | ForEach-Object { "- $($now[$_].Name)" } } else { "None." }
$lines += @("", "## Gone since the earlier run", "", "A picture that is gone means a case no longer ran or no longer takes it. Say why.", "")
$lines += if ($gone.Count) { $gone | ForEach-Object { "- $($then[$_].Name)" } } else { "None." }

New-Item -ItemType Directory -Force (Split-Path -Parent $Out) | Out-Null
Set-Content -Path $Out -Value $lines -Encoding utf8
"pictures: $($changed.Count) changed, $same unchanged, $($new.Count) new, $($gone.Count) gone; list in $Out"
