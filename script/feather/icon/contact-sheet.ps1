# Builds target\feather-icon\contact-sheet.png from the candidate PNGs (System.Drawing, bicubic).
param([string]$Out = (Join-Path $PSScriptRoot '..\..\..\target\feather-icon'),
      [string[]]$Names = @('a', 'b', 'c'),
      [string]$SheetName = 'contact-sheet.png')
Add-Type -AssemblyName System.Drawing
$Names = @($Names -split ",")
$Out = (Resolve-Path $Out).Path
$backgrounds = [ordered]@{ '#1E1E1E' = '#F3F3F3'; '#F3F3F3' = '#1E1E1E' }
$cellWidth = 360; $rowHeight = 280; $labelWidth = 70
$sheet = New-Object System.Drawing.Bitmap ($labelWidth + 2 * $cellWidth), ($Names.Count * $rowHeight)
$g = [System.Drawing.Graphics]::FromImage($sheet)
$g.InterpolationMode = 'HighQualityBicubic'; $g.SmoothingMode = 'HighQuality'; $g.PixelOffsetMode = 'HighQuality'; $g.TextRenderingHint = 'AntiAlias'
$font = New-Object System.Drawing.Font 'Segoe UI', 32, ([System.Drawing.FontStyle]::Bold)
$g.Clear([System.Drawing.Color]::White)
$row = 0
foreach ($name in $Names) {
    $source = [System.Drawing.Image]::FromFile((Join-Path $Out "candidate-$name.png"))
    $y0 = $row * $rowHeight
    $g.DrawString($name.ToUpper(), $font, [System.Drawing.Brushes]::Black, 12, $y0 + 100)
    $column = 0
    foreach ($background in $backgrounds.Keys) {
        $x0 = $labelWidth + $column * $cellWidth
        $color = [System.Drawing.ColorTranslator]::FromHtml($background)
        $g.FillRectangle((New-Object System.Drawing.SolidBrush $color), $x0, $y0, $cellWidth, $rowHeight)
        $g.DrawImage($source, $x0 + 12, $y0 + 12, 256, 256)
        $y = $y0 + 24
        foreach ($size in 48, 16) {
            # Each reduced size is its own bicubic resample of the 1024 px source, then drawn 1:1.
            $small = New-Object System.Drawing.Bitmap $size, $size
            $sg = [System.Drawing.Graphics]::FromImage($small)
            $sg.InterpolationMode = 'HighQualityBicubic'; $sg.PixelOffsetMode = 'HighQuality'
            $sg.DrawImage($source, 0, 0, $size, $size); $sg.Dispose()
            $g.DrawImageUnscaled($small, $x0 + 290, $y)
            $small.Dispose(); $y += $size + 30
        }
        $column++
    }
    $source.Dispose(); $row++
}
$sheet.Save((Join-Path $Out $SheetName))
$g.Dispose(); $sheet.Dispose()
