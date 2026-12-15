$ErrorActionPreference = 'Stop'

# Slate's Installed apps entry (DisplayName "Slate", publisher James Cupps) runs the installed Slate.exe with
# --uninstall; --quiet makes it ask nothing.
[array]$key = Get-UninstallRegistryKey -SoftwareName 'Slate' | Where-Object { $_.Publisher -eq 'James Cupps' }

if ($key.Count -eq 1) {
  $exe = ($key[0].UninstallString -replace '^"([^"]+)".*$', '$1')
  Uninstall-ChocolateyPackage -PackageName $env:ChocolateyPackageName -FileType 'exe' `
    -SilentArgs '--uninstall --quiet' -File $exe -ValidExitCodes @(0)
} elseif ($key.Count -eq 0) {
  Write-Warning "Slate's Installed apps entry wasn't found: it may have been uninstalled already."
} else {
  Write-Warning "$($key.Count) entries named Slate were found; uninstall it from Installed apps."
}
