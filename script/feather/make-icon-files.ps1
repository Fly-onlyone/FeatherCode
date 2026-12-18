<#
.SYNOPSIS
Writes the application icon files from one square master PNG with transparency.

.DESCRIPTION
Produces the multi-size Windows .ico files and the PNG files under crates/zed/resources.
Feather IDE has one release channel, so every channel variant gets the same artwork.

.EXAMPLE
pwsh script/feather/make-icon-files.ps1 -Master script/feather/icon/feather-1024.png
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Master,
    [string]$ResourcesDir = (Join-Path $PSScriptRoot '..\..\crates\zed\resources'),
    [int[]]$IcoSizes = @(16, 20, 24, 32, 40, 48, 64, 256)
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

function New-ResizedBitmap([System.Drawing.Image]$Source, [int]$Size) {
    $bitmap = [System.Drawing.Bitmap]::new($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $attributes = [System.Drawing.Imaging.ImageAttributes]::new()
        # Without edge wrapping the bicubic filter blends the border pixels with transparent black.
        $attributes.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
        $destination = [System.Drawing.Rectangle]::new(0, 0, $Size, $Size)
        $graphics.DrawImage($Source, $destination, 0, 0, $Source.Width, $Source.Height, [System.Drawing.GraphicsUnit]::Pixel, $attributes)
        $attributes.Dispose()
    }
    finally {
        $graphics.Dispose()
    }
    return $bitmap
}

function Get-PngBytes([System.Drawing.Bitmap]$Bitmap) {
    $stream = [System.IO.MemoryStream]::new()
    try {
        $Bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
        return , $stream.ToArray()
    }
    finally {
        $stream.Dispose()
    }
}

function Get-IconBitmapBytes([System.Drawing.Bitmap]$Bitmap) {
    $size = $Bitmap.Width
    $stream = [System.IO.MemoryStream]::new()
    $writer = [System.IO.BinaryWriter]::new($stream)
    try {
        $maskRowBytes = [int]([math]::Ceiling($size / 32.0) * 4)
        $writer.Write([uint32]40)
        $writer.Write([int32]$size)
        # An icon bitmap stores the colour rows followed by the mask rows, so its height is doubled.
        $writer.Write([int32]($size * 2))
        $writer.Write([uint16]1)
        $writer.Write([uint16]32)
        $writer.Write([uint32]0)
        $writer.Write([uint32]($size * $size * 4 + $maskRowBytes * $size))
        $writer.Write([int32]0)
        $writer.Write([int32]0)
        $writer.Write([uint32]0)
        $writer.Write([uint32]0)

        $rectangle = [System.Drawing.Rectangle]::new(0, 0, $size, $size)
        $data = $Bitmap.LockBits($rectangle, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        try {
            $row = [byte[]]::new($size * 4)
            for ($y = $size - 1; $y -ge 0; $y--) {
                $rowPointer = [IntPtr]::Add($data.Scan0, $y * $data.Stride)
                [System.Runtime.InteropServices.Marshal]::Copy($rowPointer, $row, 0, $row.Length)
                $writer.Write($row)
            }
        }
        finally {
            $Bitmap.UnlockBits($data)
        }
        $writer.Write([byte[]]::new($maskRowBytes * $size))
        $writer.Flush()
        return , $stream.ToArray()
    }
    finally {
        $writer.Dispose()
        $stream.Dispose()
    }
}

function Write-IconFile([string]$Path, [System.Collections.Generic.List[object]]$Images) {
    $stream = [System.IO.File]::Create($Path)
    $writer = [System.IO.BinaryWriter]::new($stream)
    try {
        $writer.Write([uint16]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]$Images.Count)
        $offset = 6 + 16 * $Images.Count
        foreach ($image in $Images) {
            # A directory entry stores 256 as 0.
            $dimension = if ($image.Size -ge 256) { 0 } else { $image.Size }
            $writer.Write([byte]$dimension)
            $writer.Write([byte]$dimension)
            $writer.Write([byte]0)
            $writer.Write([byte]0)
            $writer.Write([uint16]1)
            $writer.Write([uint16]32)
            $writer.Write([uint32]$image.Bytes.Length)
            $writer.Write([uint32]$offset)
            $offset += $image.Bytes.Length
        }
        foreach ($image in $Images) {
            $writer.Write([byte[]]$image.Bytes)
        }
    }
    finally {
        $writer.Dispose()
        $stream.Dispose()
    }
}

$masterPath = (Resolve-Path $Master).Path
$resources = (Resolve-Path $ResourcesDir).Path
$source = [System.Drawing.Image]::FromFile($masterPath)
try {
    if ($source.Width -ne $source.Height) {
        throw "The master image must be square, got $($source.Width)x$($source.Height)."
    }
    if ($source.Width -lt 1024) {
        throw "The master image must be at least 1024 px wide, got $($source.Width)."
    }

    $images = [System.Collections.Generic.List[object]]::new()
    foreach ($size in ($IcoSizes | Sort-Object)) {
        $bitmap = New-ResizedBitmap $source $size
        try {
            # Bitmap entries below 256 px keep the file readable by older resource tools; 256 px is stored as PNG.
            $bytes = if ($size -ge 256) { Get-PngBytes $bitmap } else { Get-IconBitmapBytes $bitmap }
            $images.Add([pscustomobject]@{ Size = $size; Bytes = $bytes })
        }
        finally {
            $bitmap.Dispose()
        }
    }

    foreach ($variant in @('app-icon', 'app-icon-preview', 'app-icon-nightly', 'app-icon-dev')) {
        Write-IconFile (Join-Path $resources "windows\$variant.ico") $images
        foreach ($entry in @(@{ Suffix = ''; Size = 512 }, @{ Suffix = '@2x'; Size = 1024 })) {
            $bitmap = New-ResizedBitmap $source $entry.Size
            try {
                $bitmap.Save((Join-Path $resources "$variant$($entry.Suffix).png"), [System.Drawing.Imaging.ImageFormat]::Png)
            }
            finally {
                $bitmap.Dispose()
            }
        }
    }
}
finally {
    $source.Dispose()
}

$check = [System.Drawing.Icon]::new((Join-Path $resources 'windows\app-icon.ico'), 256, 256)
try {
    Write-Output "Wrote icon files to $resources ($($images.Count) sizes in each .ico, largest loads as $($check.Width)x$($check.Height))."
}
finally {
    $check.Dispose()
}
