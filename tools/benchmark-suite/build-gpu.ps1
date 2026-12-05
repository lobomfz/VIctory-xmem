$ErrorActionPreference = 'Stop'
$previousRevision = $env:BENCH_GPU_REVISION
Push-Location (Join-Path $PSScriptRoot '../..')
try {
    $changes = git status --porcelain -- Cargo.toml Cargo.lock crates
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not verify the production source state.'
    }
    if ($changes) {
        throw 'Commit the production source changes before building a revision-bound GPU probe.'
    }
    $revision = git rev-parse --verify HEAD
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not determine the production revision.'
    }
    $env:BENCH_GPU_REVISION = $revision.Trim()

    $executables = @(
        cargo test --locked --release -p victory-gpu --lib --no-run --message-format=json |
            ForEach-Object {
                $message = ConvertFrom-Json -InputObject $_
                if ($message.reason -eq 'compiler-artifact' -and
                    $message.target.name -eq 'victory_gpu' -and
                    $message.profile.test -and $message.executable) {
                    $message.executable
                }
            }
    )
    if ($LASTEXITCODE -ne 0) {
        throw 'Cargo could not build the native Windows GPU probe.'
    }
    if ($executables.Count -ne 1) {
        throw "Expected one victory_gpu test executable, found $($executables.Count)."
    }
    $destination = Join-Path (Get-Location) 'local/benchmarks/gpu'
    New-Item -ItemType Directory -Force -Path $destination | Out-Null
    $output = Join-Path $destination 'rtbench.exe'
    $candidate = Join-Path $destination ('rtbench.' + [guid]::NewGuid().ToString() + '.tmp')
    try {
        Copy-Item -LiteralPath $executables[0] -Destination $candidate
        Move-Item -LiteralPath $candidate -Destination $output -Force
    } finally {
        if (Test-Path -LiteralPath $candidate) {
            Remove-Item -LiteralPath $candidate
        }
    }
    Write-Output "Built $output for $env:BENCH_GPU_REVISION"
} finally {
    $env:BENCH_GPU_REVISION = $previousRevision
    Pop-Location
}
