# Accept direct script invocation as well as loading the function with Invoke-Expression.
param(
    [string]$Server,
    [Alias('Key')][string]$NodeKey,
    [string]$Fingerprint
)

function Install-GhostHand {
    param(
        [Parameter(Mandatory = $true)][string]$Server,
        [Parameter(Mandatory = $true)][Alias('Key')][string]$NodeKey,
        [string]$Fingerprint = ''
    )

    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Open PowerShell as Administrator and run the GhostHand install command again.'
    }
    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -or [Environment]::OSVersion.Version.Build -lt 19041) {
        throw 'GhostHand requires 64-bit PowerShell on Windows 10 (build 19041) or later, x64.'
    }
    $origin = [uri]$Server
    if (-not $origin.IsAbsoluteUri -or $origin.AbsolutePath -ne '/' -or $origin.UserInfo -or $origin.Query -or $origin.Fragment -or
        ($origin.Scheme -ne 'https' -and ($origin.Scheme -ne 'http' -or -not $origin.IsLoopback))) {
        throw 'Use the HTTPS controller origin to install GhostHand.'
    }

    $serviceName = 'GhostHandSvc'
    $installDir = Join-Path $env:ProgramFiles 'GhostHand'
    $launcher = Join-Path $installDir 'ghosthand-launcher.exe'
    $timeout = [TimeSpan]::FromSeconds(30)

    function Assert-GhostHandServicePath {
        $image = Get-ItemPropertyValue -LiteralPath "HKLM:\SYSTEM\CurrentControlSet\Services\$serviceName" -Name ImagePath
        $path = [regex]::Escape($launcher)
        if ($image -notmatch ('^(?:"' + $path + '"|' + $path + ')(?:\s|$)')) {
            throw "GhostHandSvc points outside the expected installation. Expected $launcher."
        }
    }

    function Stop-GhostHandService($service) {
        $service.Refresh()
        if ($service.Status -eq 'StartPending') {
            $wait = [Diagnostics.Stopwatch]::StartNew()
            while ($service.Status -eq 'StartPending' -and $wait.Elapsed -lt $timeout) {
                Start-Sleep -Milliseconds 250
                $service.Refresh()
            }
        }
        if ($service.Status -ne 'Stopped') {
            if ($service.Status -ne 'StopPending') { $service.Stop() }
            $service.WaitForStatus('Stopped', $timeout)
        }
    }

    function Move-InstallFile($source, $destination) {
        # SCM can report Stopped just before Windows releases the executable.
        for ($attempt = 0; ; $attempt++) {
            try {
                [IO.File]::Move($source, $destination)
                return
            } catch [IO.IOException], [UnauthorizedAccessException] {
                if ($attempt -ge 40 -or [IO.File]::Exists($destination)) { throw }
                Start-Sleep -Milliseconds 250
            }
        }
    }

    $Server = $origin.GetLeftPart([UriPartial]::Authority)
    $baseUrl = $Server + '/api/agent/install/windows/'
    $headers = @{ Authorization = 'Bearer ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($NodeKey)) }
    $manifest = Invoke-RestMethod -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 120 -Uri ($baseUrl + 'manifest') -Headers $headers
    $names = 'GhostHand.Helper.exe', 'ghosthand-core.exe', 'ghosthand-launcher.exe'
    $stage = Join-Path $env:ProgramFiles ('GhostHand.install-' + [guid]::NewGuid().ToString('N'))
    $lock = $null
    $service = $null
    $wasRunning = $false
    $starting = $false
    $createdDir = $false
    $keepBackup = $false
    $versionBackup = $null
    $installed = @()
    $backups = @()
    try {
        New-Item -Path $stage -ItemType Directory | Out-Null
        foreach ($name in $names) {
            $entries = @($manifest | Where-Object { $_.name -ceq $name })
            if ($entries.Count -ne 1 -or $entries[0].sha256 -notmatch '^[0-9a-f]{64}$') {
                throw "Invalid GhostHand manifest entry for $name."
            }
            $download = Join-Path $stage $name
            Write-Host "Downloading $name..."
            Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 1200 -Uri ($baseUrl + 'files/' + $name) -Headers $headers -OutFile $download
            if ((Get-Item -LiteralPath $download).Length -ne $entries[0].size -or
                (Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash -ne $entries[0].sha256) {
                throw "Checksum mismatch for $name. Run the install command again after uploads are complete."
            }
        }

        # The service starts in its own environment. Protect the file before writing the key.
        $configName = 'ghosthand-service.json'
        $configPath = Join-Path $stage $configName
        [IO.File]::Create($configPath).Dispose()
        $acl = Get-Acl -LiteralPath $configPath
        $acl.SetSecurityDescriptorSddlForm('D:P(A;;FA;;;SY)(A;;FA;;;BA)', 'Access')
        Set-Acl -LiteralPath $configPath -AclObject $acl
        $config = @{ server = $Server; key = $NodeKey; fingerprint = $Fingerprint } | ConvertTo-Json -Compress
        [IO.File]::WriteAllText($configPath, $config, [Text.UTF8Encoding]::new($false))
        $names += $configName

        $lock = [IO.FileStream]::new("$installDir.install.lock", [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 1, [IO.FileOptions]::DeleteOnClose)
        if (Test-Path -LiteralPath $installDir) {
            $dir = Get-Item -LiteralPath $installDir -Force
            if (-not $dir.PSIsContainer -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw 'GhostHand installation path must be a regular directory.'
            }
        } else {
            New-Item -Path $installDir -ItemType Directory | Out-Null
            $createdDir = $true
        }

        $service = Get-Service -Name $serviceName -ErrorAction SilentlyContinue
        if ($service) {
            Assert-GhostHandServicePath
            $wasRunning = $service.Status -in 'Running', 'StartPending'
            Write-Host 'Stopping GhostHand for upgrade...'
            Stop-GhostHandService $service
        }

        # An interrupted pipeline can skip catch and still run finally. Retain
        # backups until either startup or rollback has completed.
        $keepBackup = $true
        foreach ($name in $names) {
            $target = Join-Path $installDir $name
            if (Test-Path -LiteralPath $target) {
                if ([IO.File]::GetAttributes($target) -band [IO.FileAttributes]::ReparsePoint) {
                    throw "Refusing to overwrite a link at $target."
                }
                Move-InstallFile $target (Join-Path $stage "$name.old")
                $backups += $name
            }
            Move-InstallFile (Join-Path $stage $name) $target
            $installed += $name
        }

        # A previous online update may have selected a version outside Program Files.
        $dataRoot = [Environment]::GetEnvironmentVariable('GH_LAUNCHER_ROOT', 'Machine')
        if (-not $dataRoot) { $dataRoot = Join-Path $env:ProgramData 'GhostHand' }
        $runtime = Join-Path $dataRoot 'runtime'
        $versions = Join-Path $runtime 'versions.json'
        if ([IO.File]::Exists($versions)) {
            foreach ($path in $dataRoot, $runtime, $versions) {
                if ([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) {
                    throw "Refusing to update version state through a link at $path."
                }
            }
            $state = [IO.File]::ReadAllText($versions) | ConvertFrom-Json
            if ($state.active -ne 'base' -or $state.trial) {
                $previous = if ($state.trial) { $state.trial.fallback } else { $state.active }
                if ($previous -notmatch '^(base|[0-7][0-9A-HJKMNP-TV-Z]{25})$') {
                    throw 'Invalid GhostHand version state.'
                }
                $state.active = 'base'
                $state.PSObject.Properties.Remove('trial')
                $state | Add-Member -NotePropertyName previous -NotePropertyValue $previous -Force
                $state | Add-Member -NotePropertyName lifecycle_state -NotePropertyValue 'confirmed' -Force
                $temp = "$versions.$([guid]::NewGuid().ToString('N'))"
                try {
                    [IO.File]::WriteAllText($temp, ($state | ConvertTo-Json -Depth 20 -Compress))
                    [IO.File]::Replace($temp, $versions, "$temp.old")
                    $versionBackup = "$temp.old"
                } finally {
                    [IO.File]::Delete($temp)
                }
            }
        }

        $starting = $true
        if ($service) {
            try {
                $service.Start()
            } catch {
                $rootErr = $_.Exception
                while ($rootErr.InnerException) { $rootErr = $rootErr.InnerException }
                throw "Failed to start $serviceName`: $($rootErr.Message)"
            }
        } else {
            $savedServer, $savedKey, $savedFingerprint = $env:GH_SERVER, $env:GH_KEY, $env:GH_FINGERPRINT
            try {
                $env:GH_SERVER = $Server
                $env:GH_KEY = $NodeKey
                $env:GH_FINGERPRINT = $Fingerprint
                & $launcher install
                if ($LASTEXITCODE -ne 0) {
                    throw "GhostHand service installation failed (exit code $LASTEXITCODE)."
                }
            } finally {
                $env:GH_SERVER, $env:GH_KEY, $env:GH_FINGERPRINT = $savedServer, $savedKey, $savedFingerprint
            }
        }
        (Get-Service -Name $serviceName).WaitForStatus('Running', $timeout)
        $keepBackup = $false
        Write-Host 'GhostHand service is running and will connect to the controller.'
    } catch {
        $failure = $_
        try {
            if ($starting) {
                $current = Get-Service -Name $serviceName -ErrorAction SilentlyContinue
                if ($current) {
                    Assert-GhostHandServicePath
                    Stop-GhostHandService $current
                    if (-not $service) {
                        $current.Dispose()
                        & "$env:SystemRoot\System32\sc.exe" delete $serviceName
                        if ($LASTEXITCODE -ne 0) { throw 'Could not remove the incomplete service.' }
                    }
                }
            }
            foreach ($name in $installed) {
                Move-InstallFile (Join-Path $installDir $name) (Join-Path $stage $name)
            }
            foreach ($name in $backups) {
                Move-InstallFile (Join-Path $stage "$name.old") (Join-Path $installDir $name)
            }
            if ($versionBackup) {
                [IO.File]::Replace($versionBackup, $versions, "$versionBackup.failed")
                Remove-Item -LiteralPath "$versionBackup.failed" -Force -ErrorAction SilentlyContinue
                $versionBackup = $null
            }
            if ($createdDir -and -not [IO.Directory]::GetFileSystemEntries($installDir).Length) {
                [IO.Directory]::Delete($installDir)
            }
            if ($wasRunning) {
                $service.Refresh()
                if ($service.Status -eq 'StopPending') { $service.WaitForStatus('Stopped', $timeout) }
                if ($service.Status -eq 'Stopped') { $service.Start() }
                $service.WaitForStatus('Running', $timeout)
            }
            $keepBackup = $false
        } catch {
            $keepBackup = $true
            Write-Warning "Rollback incomplete. Installation files retained at $stage. $_"
            if ($versionBackup) { Write-Warning "Previous version state retained at $versionBackup." }
        }
        throw $failure
    } finally {
        if ($service) { $service.Dispose() }
        if ($lock) { $lock.Dispose() }
        if (-not $keepBackup -and $versionBackup) {
            Remove-Item -LiteralPath $versionBackup -Force -ErrorAction SilentlyContinue
        }
        if (-not $keepBackup -and (Test-Path -LiteralPath $stage)) {
            Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if ($PSBoundParameters.Count -gt 0) {
    Install-GhostHand @PSBoundParameters
}
