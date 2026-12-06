# Recovery test on a REAL folder (no virtual disk): copy a photo in, delete or shred it, try to undelete from the volume.
# Administrator terminal needed (raw volume read, read-only). Only the test copies in -Folder are touched.
# Usage: powershell -ExecutionPolicy Bypass -File tools\folder-test.ps1 -Folder D:\shredtest [-Image x.jpg] [-Methods nist,gutmann]
param([Parameter(Mandatory)][string]$Folder, [string]$Image, [string[]]$Methods = @('nist', 'random', 'gutmann', 'special'), [switch]$Mft)  # -Mft also scans the whole MFT (slow on big disks)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$exe = Join-Path $root 'target\release\eraseium.exe'
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'Run this from an administrator terminal.'; exit 1
}
$Methods = @($Methods | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if (-not $Image) { $Image = (Get-ChildItem $Folder -Filter *.jpg | Select-Object -First 1).FullName }
if (-not $Image) { Write-Host "No jpg in $Folder"; exit 1 }
$drive = (Split-Path $Folder -Qualifier)
$base = [IO.File]::ReadAllBytes($Image)
$tmp = Join-Path $env:TEMP 'eraseium-foldertest'
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue; New-Item $tmp -ItemType Directory | Out-Null
$rnd = New-Object System.Random
$report = Join-Path $root 'recovery-report-folder.txt'
$rows = @(); $i = 0
foreach ($sc in @('normal-delete') + $Methods) {
    $i++
    # each scenario gets its own size (random tail bytes after the JPEG end), so its record can't be confused with an earlier scenario's
    $orig = Join-Path $tmp "orig_$sc.jpg"
    $tail = New-Object byte[] (16 * $i); $rnd.NextBytes($tail)
    [IO.File]::WriteAllBytes($orig, $base + $tail)
    $target = Join-Path $Folder "rt_$sc.jpg"
    Copy-Item $orig $target
    Write-VolumeCache $drive.TrimEnd(':')
    # where the file lives right now (cluster extents), to look at the same place after deleting
    $ext = (fsutil file queryextents $target | ForEach-Object { if ($_ -match 'Clusters:\s*0x([0-9a-f]+)\s+LCN:\s*0x([0-9a-f]+)') { "$([Convert]::ToInt64($Matches[2],16)):$([Convert]::ToInt64($Matches[1],16))" } }) -join ','
    $cs = 0; if ((((fsutil fsinfo ntfsinfo $drive) | Where-Object { $_ -match 'Bytes Per Cluster' }) -join ' ') -match ':\s*(\d+)') { $cs = [int]$Matches[1] }
    if (-not $ext -or -not $cs) { throw "cannot read extents of $target (resident/compressed file?)" }
    Write-Host "extents: $ext (cluster $cs bytes)"
    $before = (& $exe --recover-scan $drive --original $orig --extents $ext --cluster-size $cs | Where-Object { $_ -like 'recoverable:*' }) -replace 'recoverable: ', ''
    if ($sc -eq 'normal-delete') { Remove-Item $target } else { & $exe $target -m $sc -y | Out-Null }
    Write-VolumeCache $drive.TrimEnd(':')
    $file = 'not scanned (use -Mft)'
    if ($Mft) {
        Write-Host "scanning MFT of $drive for $sc ..."
        $res = & $exe --undelete $drive --out (Join-Path $tmp "out-$sc") --original $orig 2>&1
        $file = ($res | Where-Object { $_ -like 'deleted file*' } | ForEach-Object { ($_ -split '\): ', 2)[1] }) -join ' | '
        if (-not $file) { $file = 'nothing to restore (file record emptied or gone)' }
    }
    $after = (& $exe --recover-scan $drive --original $orig --extents $ext --cluster-size $cs | Where-Object { $_ -like 'recoverable:*' }) -replace 'recoverable: ', ''
    $rows += [pscustomobject]@{ Method = $sc; AtOldLocation_BeforeDelete = $before; AtOldLocation_After = $after; MFT_undelete = $file }
    Write-Host ("{0,-14} old place after: {1} | MFT: {2}" -f $sc, $after, $file)
}
Set-Content $report ("Photo: $Image ($($base.Length) bytes + per-scenario tail), folder $Folder, volume $drive (real disk).`n`n" + ($rows | Format-List | Out-String))
Write-Host "`nReport: $report"
