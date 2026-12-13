# Draws the krust app icon, a lowercase Geist Bold "k" in rust on a
# near-black rounded square, at every size the installers and the exe need:
# krust.ico (16 to 256 px) and krust-<size>.png (32 to 1024 px).
#
#   powershell -ExecutionPolicy Bypass -File app/packaging/icons/make-icons.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$fonts = New-Object System.Drawing.Text.PrivateFontCollection
$fonts.AddFontFile((Resolve-Path "$PSScriptRoot/../../assets/fonts/Geist-Bold.ttf").Path)
$geist = $fonts.Families[0]

function New-Icon([int]$size) {
    $bitmap = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bitmap)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality

    # The square, with a hairline border so it stays visible on a black taskbar.
    $border = [math]::Max(1.0, $size / 64.0)
    $inset = $border / 2
    $side = $size - $border
    $diameter = $side * 0.45
    $square = New-Object System.Drawing.Drawing2D.GraphicsPath
    $square.AddArc($inset, $inset, $diameter, $diameter, 180, 90)
    $square.AddArc($inset + $side - $diameter, $inset, $diameter, $diameter, 270, 90)
    $square.AddArc($inset + $side - $diameter, $inset + $side - $diameter, $diameter, $diameter, 0, 90)
    $square.AddArc($inset, $inset + $side - $diameter, $diameter, $diameter, 90, 90)
    $square.CloseFigure()
    $g.FillPath((New-Object System.Drawing.SolidBrush ([System.Drawing.ColorTranslator]::FromHtml('#07080A'))), $square)
    $g.DrawPath((New-Object System.Drawing.Pen ([System.Drawing.ColorTranslator]::FromHtml('#2A2D33')), $border), $square)

    # The letter, centred on its ink box rather than on the font's line box.
    $letter = New-Object System.Drawing.Drawing2D.GraphicsPath
    $letter.AddString('k', $geist, [int][System.Drawing.FontStyle]::Bold, 100, (New-Object System.Drawing.PointF 0, 0), [System.Drawing.StringFormat]::GenericTypographic)
    $ink = $letter.GetBounds()
    $scale = ($size * 0.56) / $ink.Height
    $matrix = New-Object System.Drawing.Drawing2D.Matrix
    $matrix.Translate(-($ink.X + $ink.Width / 2), -($ink.Y + $ink.Height / 2))
    $matrix.Scale($scale, $scale, [System.Drawing.Drawing2D.MatrixOrder]::Append)
    $matrix.Translate($size / 2, $size / 2, [System.Drawing.Drawing2D.MatrixOrder]::Append)
    $letter.Transform($matrix)
    $g.FillPath((New-Object System.Drawing.SolidBrush ([System.Drawing.ColorTranslator]::FromHtml('#F07A3A'))), $letter)
    $g.Dispose()
    $bitmap
}

function Get-Png($bitmap) {
    $stream = New-Object System.IO.MemoryStream
    $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    , $stream.ToArray()
}

# A 32-bit DIB entry, as small icon sizes expect: a BITMAPINFOHEADER with the
# height doubled, bottom-up BGRA rows, then an all-zero AND mask.
function Get-Dib($bitmap) {
    $size = $bitmap.Width
    $stream = New-Object System.IO.MemoryStream
    $w = New-Object System.IO.BinaryWriter $stream
    $w.Write([uint32]40); $w.Write([int32]$size); $w.Write([int32]($size * 2))
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]0)
    $w.Write([uint32]($size * $size * 4)); $w.Write([int32]0); $w.Write([int32]0)
    $w.Write([uint32]0); $w.Write([uint32]0)
    for ($y = $size - 1; $y -ge 0; $y--) {
        for ($x = 0; $x -lt $size; $x++) {
            $c = $bitmap.GetPixel($x, $y)
            $w.Write([byte]$c.B); $w.Write([byte]$c.G); $w.Write([byte]$c.R); $w.Write([byte]$c.A)
        }
    }
    $maskRow = [math]::Ceiling($size / 32) * 4
    $w.Write((New-Object byte[] ($maskRow * $size)))
    $w.Flush()
    , $stream.ToArray()
}

foreach ($size in 32, 128, 256, 512, 1024) {
    $bitmap = New-Icon $size
    $bitmap.Save("$PSScriptRoot/krust-$size.png", [System.Drawing.Imaging.ImageFormat]::Png)
    $bitmap.Dispose()
}

$entries = foreach ($size in 16, 24, 32, 48, 64, 256) {
    $bitmap = New-Icon $size
    $data = if ($size -eq 256) { Get-Png $bitmap } else { Get-Dib $bitmap }
    $bitmap.Dispose()
    [pscustomobject]@{ Size = $size; Data = $data }
}
$stream = [System.IO.File]::Create("$PSScriptRoot/krust.ico")
$w = New-Object System.IO.BinaryWriter $stream
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$entries.Count)
$offset = 6 + 16 * $entries.Count
foreach ($e in $entries) {
    $dim = if ($e.Size -eq 256) { 0 } else { $e.Size }
    $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$e.Data.Length); $w.Write([uint32]$offset)
    $offset += $e.Data.Length
}
foreach ($e in $entries) { $w.Write([byte[]]$e.Data) }
$w.Dispose()
Get-ChildItem $PSScriptRoot -Filter 'krust*' | Format-Table Name, Length -AutoSize | Out-String | Write-Output
