# Installs the moonlight-rs client and host on Windows from a GitHub release.
#
#   irm https://arkits.github.io/moonlight-rs/install.ps1 | iex
#
# Settings, as environment variables set before running it:
#   MOONLIGHT_INSTALL_DIR   where the release goes   (%LOCALAPPDATA%\Programs\moonlight-rs)
#   MOONLIGHT_VERSION       release tag to install   (nightly)
#   MOONLIGHT_UNINSTALL=1   remove a previous install instead
#
# Running it again updates an existing install in place. It adds the install
# directory to your user PATH and creates Start menu shortcuts.

function Install-MoonlightRs {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'  # Invoke-WebRequest is very slow with the progress bar on.

    $repo = 'arkits/moonlight-rs'
    $pkg = 'moonlight-rs-windows-x86_64'
    $dir = if ($env:MOONLIGHT_INSTALL_DIR) { $env:MOONLIGHT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\moonlight-rs' }
    $version = if ($env:MOONLIGHT_VERSION) { $env:MOONLIGHT_VERSION } else { 'nightly' }
    $startMenu = Join-Path ([Environment]::GetFolderPath('Programs')) 'moonlight-rs'

    function Step($msg) { Write-Host "==> $msg" -ForegroundColor Cyan }

    function Test-Owned($path) {
        if (-not (Test-Path $path)) { return }
        if (-not (Get-ChildItem -Force $path | Select-Object -First 1)) { return }
        if (Test-Path (Join-Path $path 'moonlight.exe')) { return }
        throw "$path exists and doesn't look like a moonlight-rs install; not touching it"
    }

    function Set-UserPath([bool]$add) {
        $current = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = @(if ($current) { $current -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ne $dir.TrimEnd('\')) } })
        if ($add) { $parts += $dir }
        [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
    }

    if ($env:MOONLIGHT_UNINSTALL -eq '1') {
        Test-Owned $dir
        Get-Process moonlight, moonlight-host, moonlight-host-app -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and $_.Path.StartsWith($dir) } | Stop-Process -Force
        if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
        if (Test-Path $startMenu) { Remove-Item -Recurse -Force $startMenu }
        Set-UserPath $false
        Step "Removed $dir, its PATH entry and the Start menu shortcuts"
        Write-Host 'Settings and paired hosts are kept; see https://arkits.github.io/moonlight-rs/docs/installation/#uninstall'
        return
    }

    if (-not [Environment]::Is64BitOperatingSystem) { throw 'moonlight-rs needs 64-bit Windows' }
    if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') {
        Write-Warning 'There is no ARM64 build yet; installing the x86_64 build, which runs under emulation.'
    }
    Test-Owned $dir

    $base = "https://github.com/$repo/releases/download/$version"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("moonlight-rs-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Step "Downloading $pkg ($version)"
        $zip = Join-Path $tmp "$pkg.zip"
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$pkg.zip" -OutFile $zip

        # Verify against the release's SHA256SUMS when it has one.
        $sums = $null
        try { $sums = (Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS").Content } catch {}
        if ($sums) {
            if ($sums -is [byte[]]) { $sums = [Text.Encoding]::UTF8.GetString($sums) }
            $pattern = "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape("$pkg.zip"))\s*$"
            $want = $null
            foreach ($l in $sums -split "`n") { if ($l -match $pattern) { $want = $Matches[1]; break } }
            $got = (Get-FileHash -Algorithm SHA256 $zip).Hash
            if (-not $want) { Write-Warning 'could not verify the checksum' }
            elseif ($want -ne $got) { throw "checksum mismatch for $pkg.zip (expected $want, got $got)" }
            else { Write-Host 'checksum OK' -ForegroundColor DarkGray }
        } else {
            Write-Warning 'this release has no SHA256SUMS; skipping checksum verification'
        }

        Expand-Archive -Path $zip -DestinationPath $tmp -Force
        $src = Join-Path $tmp $pkg
        if (-not (Test-Path (Join-Path $src 'moonlight.exe'))) { throw 'unexpected archive layout' }

        Step "Installing to $dir"
        $running = Get-Process moonlight, moonlight-host, moonlight-host-app -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and $_.Path.StartsWith($dir) }
        if ($running) { throw 'moonlight-rs is running; quit the client and host, then run this again' }
        if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
        New-Item -ItemType Directory -Force -Path (Split-Path $dir) | Out-Null
        Move-Item $src $dir
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }

    Set-UserPath $true
    if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }

    New-Item -ItemType Directory -Force -Path $startMenu | Out-Null
    $shell = New-Object -ComObject WScript.Shell
    foreach ($s in @(@('Moonlight', 'moonlight.exe'), @('Moonlight Host', 'moonlight-host-app.exe'))) {
        $lnk = $shell.CreateShortcut((Join-Path $startMenu "$($s[0]).lnk"))
        $lnk.TargetPath = Join-Path $dir $s[1]
        $lnk.WorkingDirectory = $dir
        $lnk.Save()
    }

    Step "Installed moonlight-rs $version"
    Write-Host '  moonlight            client'
    Write-Host '  moonlight-host-app   host (desktop app)'
    Write-Host '  moonlight-host       host (headless CLI)'
    Write-Host ''
    Write-Host 'Both apps are in the Start menu. Open a new terminal to use the commands.'
    Write-Host 'Virtual gamepads on the host need ViGEmBus: https://github.com/nefarius/ViGEmBus/releases'
    Write-Host ''
    Write-Host 'Next: https://arkits.github.io/moonlight-rs/docs/first-stream/'
}

Install-MoonlightRs
