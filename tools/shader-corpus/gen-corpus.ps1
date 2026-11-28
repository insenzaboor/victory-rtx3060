<#
.SYNOPSIS
Builds the local shader corpus: each case in tools/shader-corpus/cases
compiled by the console (Scarlett) compiler and by the PC compiler, for the
differential test `emit::corpus_tests` of victory-shader.

.DESCRIPTION
The console compiler is the Xbox GDK's; its output, and its disassembly,
must never be committed (docs/asset-policy.md), so everything this script
writes goes to the corpus directory outside the repository (default
C:\GDK\corpus, or VICTORY_GDK_CORPUS). The test reads that directory when it
exists and skips when it does not.

For every case and variant, and every console wave size the case asks for:

  <id>.console.<entry>.bin   console container (DXBC, DXIL + GFX10 code)
  <id>.console.<entry>.lst   its listing (DXIL and GFX10 disassembly, -Fc)
  <id>.pc.<entry>.bin        PC container (DXIL, signed by dxil.dll)
  manifest.txt               one line per id: tab-separated key=value

`<id>` is `<case>.<variant>.w<wave>`. A case's first lines (`//! key: value`)
say what to build:

  kind: cs | draw            compute (entry `cs`) or a draw (`vs` and `ps`)
  groups: X Y Z              groups to dispatch (cs)
  waves: 64 32               console wave sizes (64 is the compiler's default)
  compare: exact | ulp N | rel X
  flags: ...                 extra flags for both compilers
  variant: name ...          one per variant: name, then flags (-D A=1 ...);
                             `--denorm M` sets -denorm M on both compilers

The console compile defines CONSOLE and WAVE; a wave of 32 also sets the
console compiler's wave32 switch. The PC compile defines PC and WAVE, with
32-bit denormals flushed (-denorm ftz, as the console's default float mode
has them) unless the variant asks otherwise.

.PARAMETER Out
The corpus directory (default: VICTORY_GDK_CORPUS, else C:\GDK\corpus).

.PARAMETER Only
Build only cases whose name matches this wildcard.

.EXAMPLE
pwsh tools/shader-corpus/gen-corpus.ps1
pwsh tools/shader-corpus/gen-corpus.ps1 -Only wave*
#>
param(
    [string]$Out = $(if ($env:VICTORY_GDK_CORPUS) { $env:VICTORY_GDK_CORPUS } else { 'C:\GDK\corpus' }),
    [string]$Only = '*',
    [string]$ConsoleDxc = $env:VICTORY_CONSOLE_DXC,
    [string]$PcDxc = $env:VICTORY_PC_DXC
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot

function Find-Newest([string[]]$patterns) {
    foreach ($p in $patterns) {
        $hit = Get-ChildItem -Path $p -ErrorAction SilentlyContinue |
            Sort-Object { $_.FullName } -Descending | Select-Object -First 1
        if ($hit) { return $hit.FullName }
    }
    return $null
}

if (-not $ConsoleDxc) {
    $ConsoleDxc = Find-Newest @(
        'C:\GDK\build\Microsoft GDK\*\GXDK\bin\Scarlett\dxc.exe',
        "${env:ProgramFiles(x86)}\Microsoft GDK\*\GXDK\bin\Scarlett\dxc.exe")
}
if (-not $PcDxc) {
    $PcDxc = Find-Newest @("${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\dxc.exe")
}
if (-not $ConsoleDxc -or -not (Test-Path $ConsoleDxc)) { throw 'no console compiler (set VICTORY_CONSOLE_DXC)' }
if (-not $PcDxc -or -not (Test-Path $PcDxc)) { throw 'no PC compiler (set VICTORY_PC_DXC)' }

# Both compilers and the libraries beside them must carry a valid Microsoft
# signature before anything runs.
foreach ($exe in @($ConsoleDxc, $PcDxc)) {
    $dir = Split-Path $exe
    $files = @($exe) + @(Get-ChildItem -Path $dir -Filter 'dxcompiler*.dll' | ForEach-Object FullName) +
        @(Get-ChildItem -Path $dir -Filter 'dxil.dll' -ErrorAction SilentlyContinue | ForEach-Object FullName)
    foreach ($f in $files) {
        $sig = Get-AuthenticodeSignature -FilePath $f
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
            throw "refusing to run ${f}: signature $($sig.Status) by $($sig.SignerCertificate.Subject)"
        }
    }
}
Write-Host "console: $ConsoleDxc"
Write-Host "PC:      $PcDxc"

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$manifest = [System.Collections.Generic.List[string]]::new()
$failed = 0

function Invoke-Dxc([string]$dxc, [string[]]$dxcArgs) {
    $text = & $dxc @dxcArgs 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { return $text }
    return $null
}

foreach ($file in Get-ChildItem -Path (Join-Path $here 'cases') -Filter '*.hlsl' | Sort-Object Name) {
    $case = $file.BaseName
    if ($case -notlike $Only) { continue }
    $meta = @{ kind = 'cs'; groups = '1 1 1'; waves = '64 32'; compare = 'exact'; flags = '' }
    $variants = @()
    foreach ($line in Get-Content $file.FullName) {
        if ($line -notmatch '^//!\s*(\w+):\s*(.*)$') { continue }
        $key, $value = $Matches[1], $Matches[2].Trim()
        if ($key -eq 'variant') { $variants += $value } else { $meta[$key] = $value }
    }
    if (-not $variants) { $variants = @('base') }
    $entries = @(if ($meta.kind -eq 'draw') { 'vs:vs_6_5', 'ps:ps_6_5' } else { 'cs:cs_6_5' })
    $common = @('-I', $here, '-HV', '2021') + @($meta.flags -split '\s+' | Where-Object { $_ })
    foreach ($variant in $variants) {
        $parts = @($variant -split '\s+' | Where-Object { $_ })
        $vname, $vflags = $parts[0], @($parts | Select-Object -Skip 1)
        $denorm = $null
        $defines = @()
        for ($i = 0; $i -lt $vflags.Count; $i++) {
            if ($vflags[$i] -eq '--denorm') { $denorm = $vflags[++$i] } else { $defines += $vflags[$i] }
        }
        foreach ($wave in @($meta.waves -split '\s+' | Where-Object { $_ })) {
            $id = "$case.$vname.w$wave"
            $consoleFiles = @(); $pcFiles = @()
            $ok = $true
            foreach ($e in $entries) {
                $entry, $target = $e -split ':'
                $cbin = Join-Path $Out "$id.console.$entry.bin"
                $clst = Join-Path $Out "$id.console.$entry.lst"
                $pbin = Join-Path $Out "$id.pc.$entry.bin"
                $cargs = @('-T', $target, '-E', $entry, '-D', 'CONSOLE=1', '-D', "WAVE=$wave") + $common + $defines
                if ($wave -eq '32') { $cargs += @('-D', '__XBOX_ENABLE_WAVE32=1') }
                if ($denorm) { $cargs += @('-denorm', $denorm) }
                $cargs += @('-Fo', $cbin, '-Fc', $clst, $file.FullName)
                $pargs = @('-T', $target, '-E', $entry, '-D', 'PC=1', '-D', "WAVE=$wave") + $common + $defines
                $pargs += @('-denorm', $(if ($denorm) { $denorm } else { 'ftz' }))
                $pargs += @('-Fo', $pbin, $file.FullName)
                $err = Invoke-Dxc $ConsoleDxc $cargs
                if ($err) { Write-Warning "${id} ($entry), console compile failed:`n$err"; $ok = $false; break }
                $err = Invoke-Dxc $PcDxc $pargs
                if ($err) { Write-Warning "${id} ($entry), PC compile failed:`n$err"; $ok = $false; break }
                $consoleFiles += Split-Path $cbin -Leaf
                $pcFiles += Split-Path $pbin -Leaf
            }
            if (-not $ok) { $failed++; continue }
            $groups = ($meta.groups -split '\s+' | Where-Object { $_ }) -join ','
            $manifest.Add((@(
                "id=$id", "case=$case", "variant=$vname", "kind=$($meta.kind)", "wave=$wave",
                "groups=$groups", "compare=$($meta.compare -replace '\s+', ':')",
                "console=$($consoleFiles -join ',')", "pc=$($pcFiles -join ',')"
            ) -join "`t"))
            Write-Host "built $id"
        }
    }
}

$manifestPath = Join-Path $Out 'manifest.txt'
if ($Only -ne '*' -and (Test-Path $manifestPath)) {
    # Keep the other cases' lines.
    $built = @($manifest | ForEach-Object { ($_ -split "`t")[0] })
    $kept = @(Get-Content $manifestPath | Where-Object { $_ -and (($_ -split "`t")[0] -notin $built) })
    $manifest = [System.Collections.Generic.List[string]]::new([string[]]($kept + $manifest))
}
$header = "# shader corpus: console $ConsoleDxc; PC $PcDxc; built $(Get-Date -Format s)"
Set-Content -Path $manifestPath -Value (@($header) + @($manifest | Sort-Object)) -Encoding utf8
Write-Host "$($manifest.Count) entries in $manifestPath; $failed failed"
if ($failed) { exit 1 }
