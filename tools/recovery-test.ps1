# Recovery test: for normal delete and every erasure method, how much of a JPEG can be undeleted/carved?
# Needs an administrator terminal (virtual disk + raw volume reads). Uses a throwaway 128 MB VHDX, never a real disk.
# Usage: powershell -ExecutionPolicy Bypass -File tools\recovery-test.ps1 [-Image photo.jpg] [-Methods nist,gutmann,special]
# Any JPEG works; without -Image it uses tools\test.jpg (not in the repo, bring your own).
param([string]$Image = (Join-Path $PSScriptRoot 'test.jpg'), [string[]]$Methods)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
try { Start-Transcript (Join-Path $root 'recovery-log.txt') -Force | Out-Null } catch {}  # a profile may already hold a transcript
$exe = Join-Path $root 'target\release\eraseium.exe'
$report = Join-Path $root 'recovery-report.txt'
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'Run this from an administrator terminal.'; exit 1
}
$Methods = @($Methods | ForEach-Object { $_ -split ',' } | Where-Object { $_ })  # -File passes "a,b" as one string
if (-not $Methods) { $Methods = & $exe --list-methods | ForEach-Object { if ($_ -match '^  (\S+)\s+\d+ pass') { $Matches[1] } } }

$work = Join-Path $env:TEMP 'eraseium-rectest'
Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
New-Item $work -ItemType Directory | Out-Null
$vhd = Join-Path $work 'test.vhdx'
$jpg = Join-Path $work 'photo.jpg'

if (-not (Test-Path $Image)) { Write-Host "No test photo at ${Image}: pass -Image some.jpg"; exit 1 }
Copy-Item $Image $jpg
$size = (Get-Item $jpg).Length

$letter = ([char[]]'RSTUVWXYZ' | Where-Object { -not (Test-Path "$($_):\") })[0]
function Dp($s) { $f = Join-Path $work 'dp.txt'; Set-Content $f $s; $o = diskpart /s $f; if ($LASTEXITCODE) { throw "diskpart failed:`n$o" } }

$rows = @()
try {
    $scenarios = @('normal-delete') + $Methods
    foreach ($sc in $scenarios) {
        # brand-new virtual disk per scenario: guaranteed zero-filled, no leftovers from earlier runs
        Remove-Item $vhd -ErrorAction SilentlyContinue
        Dp "create vdisk file=`"$vhd`" maximum=128 type=expandable`nselect vdisk file=`"$vhd`"`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick label=ERTEST`nassign letter=$letter"
        New-Item "$($letter):\t" -ItemType Directory | Out-Null
        Copy-Item $jpg "$($letter):\t\photo.jpg"
        Write-VolumeCache $letter
        if ($sc -eq 'normal-delete') { Remove-Item "$($letter):\t\photo.jpg" } else { & $exe "$($letter):\t\photo.jpg" -m $sc -y | Out-Null }
        Write-VolumeCache $letter
        $out = Join-Path $work "out-$sc"
        $res = & $exe --undelete "$($letter):" --out $out --original $jpg --carve 2>&1
        $file = ($res | Where-Object { $_ -like 'deleted file*' } | ForEach-Object { ($_ -split '\): ', 2)[1] }) -join ' | '
        if (-not $file) { $file = 'nothing to restore (file record emptied or gone)' }
        $carved = ($res | Where-Object { $_ -like 'carving:*' }) -replace 'carving: ', ''
        $carvedBest = ($res | Where-Object { $_ -like '*carved *' } | ForEach-Object { ($_ -split ' - ', 2)[1] }) -join ' | '
        $scan = (& $exe --recover-scan "$($letter):" --original $jpg | Where-Object { $_ -like 'recoverable:*' }) -replace 'recoverable: ', ''
        Dp "select vdisk file=`"$vhd`"`ndetach vdisk"
        $rows += [pscustomobject]@{ Method = $sc; MFT_recovery = $file; Carving = "$carved $carvedBest".Trim(); SectorScan = $scan }
        Write-Host ("{0,-14} {1}" -f $sc, $file)
    }
} finally {
    try { Dp "select vdisk file=`"$vhd`"`ndetach vdisk" } catch {}
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
$txt = "Original: photo.jpg, $size bytes, on a fresh 128 MB NTFS VHDX per scenario.`n`n" + ($rows | Format-List | Out-String)
Set-Content $report $txt
Write-Host "`nReport: $report"
