# Back up the reviewed main commit. Never stage local files or overwrite external edits.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
function Invoke-ProjectGit {
    & git @args
    if ($LASTEXITCODE -ne 0) { throw "Git failed ($LASTEXITCODE) during $($args[0])" }
}

Push-Location -LiteralPath $PSScriptRoot
try {
    if ((Invoke-ProjectGit branch --show-current) -ne 'main' -or (Invoke-ProjectGit status --porcelain)) {
        throw 'Review and commit the changes on main before saving.'
    }
    $commit = Invoke-ProjectGit rev-parse HEAD
    $origin = Invoke-ProjectGit remote get-url origin
    $failures = @()
    try {
        Invoke-ProjectGit push origin "${commit}:refs/heads/main"
        $remote = Invoke-ProjectGit ls-remote --exit-code origin refs/heads/main
        if (($remote -split '\s+')[0] -ne $commit) { throw 'Remote commit differs.' }
        Write-Output "GitHub verified $commit"
    } catch { $failures += "GitHub backup failed. $_" }

    try {
        # Configure with git config --local tbot.backupVolume (Get-Volume -DriveLetter D).UniqueId
        $volumeId = Invoke-ProjectGit config --local --get tbot.backupVolume
        $volume = Get-Volume | Where-Object { $_.UniqueId -eq $volumeId }
        if (!$volume.DriveLetter) { throw 'The configured backup drive is unavailable.' }
        $dest = "$($volume.DriveLetter):\Projects\TBot-iOS"
        if (!(Test-Path -LiteralPath $dest)) {
            Invoke-ProjectGit clone --no-local --branch main --single-branch -- $PSScriptRoot $dest
            Invoke-ProjectGit -C $dest remote set-url origin $origin
        }
        if (!(Test-Path -LiteralPath "$dest\.git" -PathType Container) -or
            (Invoke-ProjectGit -C $dest remote get-url origin) -ne $origin -or
            (Invoke-ProjectGit -C $dest branch --show-current) -ne 'main' -or
            (Invoke-ProjectGit -C $dest status --porcelain)) {
            throw 'Unexpected repository or local edits on the backup drive.'
        }
        Invoke-ProjectGit -C $dest fetch --no-tags $PSScriptRoot main
        Invoke-ProjectGit -C $dest merge --ff-only $commit
        Invoke-ProjectGit -C $dest fsck --full --no-dangling
        if ((Invoke-ProjectGit -C $dest rev-parse HEAD) -ne $commit -or (Invoke-ProjectGit -C $dest status --porcelain)) {
            throw 'External copy does not match.'
        }
        Write-Output "External drive verified $commit at $dest"
    } catch { $failures += "External backup failed. $_" }
    if ($failures.Count) { throw ($failures -join [Environment]::NewLine) }
} finally {
    Pop-Location
}
