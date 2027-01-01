param(
    [ValidatePattern('^[a-z0-9][a-z0-9_-]{0,47}$')]
    [string]$Agent = 'atlas'
)

& {
    param([string]$Name)

    $ErrorActionPreference = 'Stop'
    $installer = wsl.exe -- mktemp
    if ($LASTEXITCODE -ne 0 -or -not $installer) {
        throw 'Open a working WSL distribution and install Git, Rust 1.89+, and curl in it.'
    }
    $installer = $installer.Trim()
    try {
        wsl.exe -- curl -fsS https://raw.githubusercontent.com/kategar777/MultiHarness/main/quickstart/install.sh -o $installer
        if ($LASTEXITCODE -ne 0) { throw 'Could not download the Dibs installer.' }
        wsl.exe -- bash $installer $Name
        if ($LASTEXITCODE -ne 0) { throw 'Dibs quick start failed in WSL.' }
    } finally {
        wsl.exe -- rm -f -- $installer
    }
} $Agent
