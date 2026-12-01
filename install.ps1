# Install prom on Windows: https://promlang.dev
#
#   irm https://promlang.dev/install.ps1 | iex
#
# Downloads the latest release of prom from GitHub, checks its SHA-256
# checksum, and puts prom.exe and its AI providers in ~\.prom\bin.
# Nothing is installed anywhere else, and no administrator rights are needed.
#
# Settings (environment variables):
#   PROM_HOME           install into $env:PROM_HOME\bin instead of ~\.prom\bin
#   PROM_VERSION        install this version (for example 0.1.0) instead of the latest
#   PROM_INSTALL_FROM   take the release files (archives and SHA256SUMS) from this
#                       directory or URL instead of GitHub; for testing a release
#
# To uninstall, delete ~\.prom (or $env:PROM_HOME).

# Everything runs inside one function, so a partly downloaded script does nothing.
function Install-Prom {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    $repo = 'promlang/prom'
    $binaries = @('prom.exe', 'prom-provider-anthropic.exe', 'prom-provider-claude-code.exe')

    function Fail([string]$message) {
        throw "prom-install: error: $message"
    }

    function Say([string]$message) {
        Write-Host "prom-install: $message"
    }

    # Windows PowerShell 5.1 may default to TLS 1.0; GitHub needs 1.2.
    if ($PSVersionTable.PSVersion.Major -lt 6) {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    }

    # 64-bit x86 is the only Windows build. Windows on ARM runs it through
    # its built-in x64 emulation.
    if (-not [Environment]::Is64BitOperatingSystem) {
        Fail "prom needs 64-bit Windows"
    }
    $target = 'x86_64-pc-windows-msvc'

    if ($env:PROM_INSTALL_FROM) {
        $base = $env:PROM_INSTALL_FROM.TrimEnd('/', '\')
    } elseif ($env:PROM_VERSION) {
        $base = "https://github.com/$repo/releases/download/v$($env:PROM_VERSION.TrimStart('v'))"
    } else {
        $base = "https://github.com/$repo/releases/latest/download"
    }

    $promHome = if ($env:PROM_HOME) { $env:PROM_HOME } else { Join-Path $HOME '.prom' }
    $installDir = Join-Path $promHome 'bin'

    function Fetch([string]$name, [string]$destination) {
        if ($base -match '^https?://') {
            $source = "$base/$name"
            try {
                Invoke-WebRequest -Uri $source -OutFile $destination -UseBasicParsing
            } catch {
                Fail "could not download $source ($($_.Exception.Message))"
            }
        } else {
            $source = Join-Path $base $name
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
                Fail "could not find $source"
            }
            Copy-Item -LiteralPath $source -Destination $destination
        }
    }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("prom-install-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $sums = Join-Path $tmp 'SHA256SUMS'
        Fetch 'SHA256SUMS' $sums

        # The checksum list names every archive of the release; pick ours.
        $pattern = '^([0-9a-fA-F]{64})\s+\*?(prom-\S+-' + [Regex]::Escape($target) + '\.zip)$'
        $match = Get-Content -LiteralPath $sums | ForEach-Object { [Regex]::Match($_.Trim(), $pattern) } |
            Where-Object { $_.Success } | Select-Object -First 1
        if (-not $match) {
            Fail "this release has no build for $target"
        }
        $expected = $match.Groups[1].Value.ToLowerInvariant()
        $archive = $match.Groups[2].Value
        $name = $archive.Substring(0, $archive.Length - '.zip'.Length)
        $version = $name.Substring('prom-'.Length, $name.Length - 'prom-'.Length - $target.Length - 1)

        Say "downloading prom $version for $target"
        $archivePath = Join-Path $tmp $archive
        Fetch $archive $archivePath

        $actual = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expected) {
            Fail "checksum mismatch for $archive (expected $expected, got $actual); nothing was installed"
        }

        $unpacked = Join-Path $tmp 'unpacked'
        Expand-Archive -LiteralPath $archivePath -DestinationPath $unpacked
        foreach ($bin in $binaries) {
            if (-not (Test-Path -LiteralPath (Join-Path (Join-Path $unpacked $name) $bin) -PathType Leaf)) {
                Fail "$archive is missing $bin; nothing was installed"
            }
        }

        New-Item -ItemType Directory -Force -Path $installDir | Out-Null
        foreach ($bin in $binaries) {
            try {
                Copy-Item -LiteralPath (Join-Path (Join-Path $unpacked $name) $bin) -Destination (Join-Path $installDir $bin) -Force
            } catch {
                Fail "could not write $(Join-Path $installDir $bin); is prom running? ($($_.Exception.Message))"
            }
        }

        Say "installed prom $version in $installDir"

        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $onPath = @($env:Path -split ';') + @("$userPath" -split ';') | Where-Object { $_.TrimEnd('\') -ieq $installDir.TrimEnd('\') }
        if ($onPath) {
            Say "run 'prom --help' to get started"
        } else {
            Say "to use prom, add it to your PATH, then open a new terminal: [Environment]::SetEnvironmentVariable('Path', `"$installDir;`" + [Environment]::GetEnvironmentVariable('Path', 'User'), 'User')"
        }
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Prom
