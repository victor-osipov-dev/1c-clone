# Shows what is in flight in this repository before starting a task.
# Usage (from the repository root):
#   powershell -ExecutionPolicy Bypass -File scripts\check_branches.ps1
#   powershell ... -File scripts\check_branches.ps1 -Base main
param(
  [string]$Base = "main"
)
$ErrorActionPreference = "Stop"
git fetch origin --prune 2>$null | Out-Null
Write-Output "== remote branches =="
git ls-remote --heads origin
Write-Output ""
$branches = git for-each-ref --format='%(refname:short)' refs/remotes/origin |
  Where-Object { $_ -notmatch 'HEAD' -and $_ -ne "origin/$Base" }
foreach ($b in $branches) {
  Write-Output "== $b (not in $Base) =="
  git log --oneline "origin/$Base..$b" 2>$null
  Write-Output ""
}
if (-not $branches) { Write-Output "No other branches." }
