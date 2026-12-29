param(
    [Parameter(Mandatory = $true)]
    [string]$OutPath
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

function New-RoundedRectPath {
    param([float]$x, [float]$y, [float]$w, [float]$h, [float]$r)
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = [Math]::Min($r * 2.0, [Math]::Min($w, $h))
    $path.AddArc($x, $y, $d, $d, 180, 90)
    $path.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $path.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $path.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    return $path
}

function Render-IconPng {
    param([int]$Size)
    $bmp = New-Object System.Drawing.Bitmap($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    $s = [float]$Size

    # Rounded macOS-style deep liquid-glass app squircle background
    $bgRect = [System.Drawing.RectangleF]::new(($s * 0.06), ($s * 0.06), ($s * 0.88), ($s * 0.88))
    $bgPath = New-RoundedRectPath $bgRect.X $bgRect.Y $bgRect.Width $bgRect.Height ($s * 0.22)
    $bgBrush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        [System.Drawing.PointF]::new(0, 0),
        [System.Drawing.PointF]::new($s, $s),
        [System.Drawing.Color]::FromArgb(255, 28, 108, 245),
        [System.Drawing.Color]::FromArgb(255, 108, 56, 228)
    )
    $g.FillPath($bgBrush, $bgPath)

    # Top specular glass sheen
    $sheenBrush = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
        [System.Drawing.PointF]::new(0, $bgRect.Y),
        [System.Drawing.PointF]::new(0, ($bgRect.Y + $bgRect.Height * 0.55)),
        [System.Drawing.Color]::FromArgb(105, 255, 255, 255),
        [System.Drawing.Color]::FromArgb(0, 255, 255, 255)
    )
    $g.FillPath($sheenBrush, $bgPath)

    # Subtle outer rim
    $rimPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(120, 255, 255, 255), [Math]::Max(1.0, $s * 0.018))
    $g.DrawPath($rimPen, $bgPath)

    # Frosted Liquid Glass dock pill across the lower half
    $pillX = $s * 0.14
    $pillY = $s * 0.56
    $pillW = $s * 0.72
    $pillH = $s * 0.24
    $pillPath = New-RoundedRectPath $pillX $pillY $pillW $pillH ($pillH * 0.45)
    $pillBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(185, 245, 249, 255))
    $g.FillPath($pillBrush, $pillPath)
    $pillPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(210, 255, 255, 255), [Math]::Max(1.0, $s * 0.014))
    $g.DrawPath($pillPen, $pillPath)

    # Four magnified wave dock tiles (center two swollen upward!)
    $tiles = @(
        @{ cx = 0.255; cy = 0.655; sz = 0.125; c1 = [System.Drawing.Color]::FromArgb(255, 52, 199, 89);  c2 = [System.Drawing.Color]::FromArgb(255, 36, 154, 72)  },
        @{ cx = 0.415; cy = 0.595; sz = 0.165; c1 = [System.Drawing.Color]::FromArgb(255, 255, 159, 10); c2 = [System.Drawing.Color]::FromArgb(255, 245, 92, 32)  },
        @{ cx = 0.585; cy = 0.575; sz = 0.185; c1 = [System.Drawing.Color]::FromArgb(255, 56, 189, 248); c2 = [System.Drawing.Color]::FromArgb(255, 26, 115, 232) },
        @{ cx = 0.745; cy = 0.655; sz = 0.125; c1 = [System.Drawing.Color]::FromArgb(255, 255, 69, 129); c2 = [System.Drawing.Color]::FromArgb(255, 214, 34, 96)  }
    )
    foreach ($t in $tiles) {
        $tw = $s * $t.sz
        $tx = $s * $t.cx - $tw * 0.5
        $ty = $s * $t.cy - $tw * 0.5
        $tp = New-RoundedRectPath $tx $ty $tw $tw ($tw * 0.26)
        $tb = [System.Drawing.Drawing2D.LinearGradientBrush]::new(
            [System.Drawing.PointF]::new($tx, $ty),
            [System.Drawing.PointF]::new($tx, ($ty + $tw)),
            $t.c1,
            $t.c2
        )
        $g.FillPath($tb, $tp)
        $tb.Dispose()
        $tp.Dispose()
    }

    $pillPen.Dispose()
    $pillBrush.Dispose()
    $pillPath.Dispose()
    $rimPen.Dispose()
    $sheenBrush.Dispose()
    $bgBrush.Dispose()
    $bgPath.Dispose()
    $g.Dispose()

    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    return $ms.ToArray()
}

$sizes = @(16, 32, 48, 64, 256)
$images = @()
foreach ($sz in $sizes) {
    $images += ,@($sz, (Render-IconPng -Size $sz))
}

$outDir = Split-Path -Parent $OutPath
if ($outDir -and -not (Test-Path $outDir)) {
    New-Item -ItemType Directory -Path $outDir -Force | Out-Null
}

$fs = [System.IO.File]::Create($OutPath)
$bw = New-Object System.IO.BinaryWriter($fs)
# ICONDIR header
$bw.Write([uint16]0)              # Reserved
$bw.Write([uint16]1)              # Type = ICO
$bw.Write([uint16]$images.Count)  # Count

$offset = 6 + (16 * $images.Count)
foreach ($img in $images) {
    $sz = [int]$img[0]
    $bytes = [byte[]]$img[1]
    $dim = if ($sz -ge 256) { [byte]0 } else { [byte]$sz }
    $bw.Write($dim)                 # Width
    $bw.Write($dim)                 # Height
    $bw.Write([byte]0)              # ColorCount
    $bw.Write([byte]0)              # Reserved
    $bw.Write([uint16]1)            # Planes
    $bw.Write([uint16]32)           # BitCount
    $bw.Write([uint32]$bytes.Length)# BytesInRes
    $bw.Write([uint32]$offset)      # ImageOffset
    $offset += $bytes.Length
}
foreach ($img in $images) {
    $bw.Write([byte[]]$img[1])
}
$bw.Flush()
$bw.Dispose()
$fs.Dispose()
Write-Output "Generated icon: $OutPath"
