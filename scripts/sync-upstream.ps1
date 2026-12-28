#Requires -Version 5.1
<#
.SYNOPSIS
    Sync upstream Jacksunwei/agy-companion updates into this custom fork without losing Viettel AI,
    then rebuild the Sidecar UI + native Windows binary and reinstall on the `local` channel.
#>
[CmdletBinding()]
param(
    [string]$UpstreamUrl = "https://github.com/Jacksunwei/agy-companion.git",
    [string]$UpstreamBranch = "main",
    [switch]$SkipGitSync,
    [switch]$Release
)

$ErrorActionPreference = "Stop"

# Ensure Git and Cargo are reachable even in shells opened before installation
foreach ($dir in @("C:\Program Files\Git\cmd", "$env:USERPROFILE\.cargo\bin")) {
    if ((Test-Path $dir) -and ($env:PATH -notlike "*$dir*")) {
        $env:PATH = "$dir;$env:PATH"
    }
}

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    if (-not $SkipGitSync) {
        if (-not (Test-Path (Join-Path $repoRoot ".git"))) {
            throw "This directory is not a git repository yet. Run 'git init' and make an initial commit first, or pass -SkipGitSync to rebuild only."
        }

        $dirty = git status --porcelain
        if ($dirty) {
            throw "Working tree has uncommitted changes. Commit or stash your edits before syncing upstream."
        }

        $remotes = git remote
        if ($remotes -notcontains "upstream") {
            Write-Host "Adding upstream remote: $UpstreamUrl" -ForegroundColor Cyan
            git remote add upstream $UpstreamUrl
            if ($LASTEXITCODE -ne 0) { throw "git remote add upstream failed" }
        }

        Write-Host "Fetching upstream/$UpstreamBranch..." -ForegroundColor Cyan
        git fetch upstream $UpstreamBranch
        if ($LASTEXITCODE -ne 0) { throw "git fetch upstream failed" }

        Write-Host "Merging upstream/$UpstreamBranch (preserving Viettel AI custom modules)..." -ForegroundColor Cyan
        git merge "upstream/$UpstreamBranch" --no-edit
        if ($LASTEXITCODE -ne 0) {
            throw "Merge conflict detected! Resolve conflicts in git, commit, then re-run '.\scripts\sync-upstream.ps1 -SkipGitSync'."
        }
    }

    Write-Host "Building Sidecar Web UI (ui/dist/index.html)..." -ForegroundColor Cyan
    npm --prefix ui ci
    if ($LASTEXITCODE -ne 0) { throw "npm ci failed" }
    npm --prefix ui run typecheck
    if ($LASTEXITCODE -ne 0) { throw "UI typecheck failed" }
    npm --prefix ui run build
    if ($LASTEXITCODE -ne 0) { throw "UI build failed" }

    $profileArgs = @("build", "-p", "companion-cli", "-j", "2")
    $binRel = "target\debug\agy-companion.exe"
    if ($Release) {
        $profileArgs += "--release"
        $binRel = "target\release\agy-companion.exe"
    }

    Write-Host "Building agy-companion binary ($binRel)..." -ForegroundColor Cyan
    & cargo @profileArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    $binPath = Join-Path $repoRoot $binRel
    Write-Host "Installing updated custom build on 'local' channel..." -ForegroundColor Cyan
    & $binPath install --channel local
    if ($LASTEXITCODE -ne 0) { throw "agy-companion install failed" }

    Write-Host ""
    Write-Host "Done! Viettel AI and your saved auth/viettel-ai.json are preserved." -ForegroundColor Green
    Write-Host "Quit Antigravity completely and launch 'Antigravity (Companion)' from Start Menu." -ForegroundColor Green
} finally {
    Pop-Location
}
