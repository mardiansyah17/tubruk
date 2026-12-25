# Install (or update) Tubruk on Windows from the latest GitHub Release:
#   irm https://raw.githubusercontent.com/mardiansyah17/tubruk/main/install.ps1 | iex
#
# The installer isn't code-signed. Browsers mark downloads as coming from the internet, which makes SmartScreen
# warn about an unknown app; curl doesn't set that mark. Trust rests on HTTPS to GitHub.
# Smart App Control, where it is turned on, checks unsigned apps with or without the mark and may still block it.

# Everything runs from a function called on the last line, so a truncated download does nothing.
# Errors are thrown: `exit` would close the terminal this is piped into.
function Install-Tubruk {
    $ErrorActionPreference = 'Stop'
    $dir = Join-Path $env:TEMP "tubruk-install-$([guid]::NewGuid())"
    $setup = Join-Path $dir 'tubruk-setup.exe'
    New-Item -ItemType Directory $dir | Out-Null
    try {
        Write-Host 'Downloading Tubruk...'
        curl.exe -fL --progress-bar --proto '=https' -o $setup https://github.com/mardiansyah17/tubruk/releases/latest/download/tubruk-setup.exe
        if ($LASTEXITCODE -ne 0) { throw "tubruk: download failed (curl exit code $LASTEXITCODE)" }

        Write-Host 'Follow the installer window to finish.'
        # Not `-Wait`: it also waits for Tubruk itself when the installer opens it at the end.
        $process = Start-Process $setup -PassThru
        $null = $process.Handle # without this, ExitCode stays empty in Windows PowerShell 5.1
        $process.WaitForExit()
        if ($process.ExitCode -ne 0) { throw "tubruk: not installed (installer exit code $($process.ExitCode))" }
        Write-Host 'Tubruk is installed. Open it from the Start menu.'
    } finally {
        Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    }
}

Install-Tubruk
