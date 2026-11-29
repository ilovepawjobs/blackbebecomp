#requires -Version 7.0
param([string]$OutputDirectory = (Join-Path ([IO.Path]::GetTempPath()) ('blackbebe-startup-' + [guid]::NewGuid())))
$ErrorActionPreference = 'Stop'

# Run in an x64 MSVC environment, or initialize the installed x64 toolchain.
if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue)) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $installation = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $installation) { throw 'An installed x64 MSVC toolchain is required.' }
    $vcvars = Join-Path $installation 'VC/Auxiliary/Build/vcvars64.bat'
    & $env:ComSpec /d /c "`"$vcvars`" >nul && set" | ForEach-Object {
        if ($_ -match '^([^=]+)=(.*)$') { [Environment]::SetEnvironmentVariable($matches[1], $matches[2], 'Process') }
    }
    if ($LASTEXITCODE -ne 0) { throw 'MSVC environment initialization failed.' }
}

if (Test-Path -LiteralPath $OutputDirectory) { throw 'Use a new output directory to keep fixtures isolated.' }
$root = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$hostSource = (Resolve-Path (Join-Path $PSScriptRoot '../blackbebe_host.c')).Path
$utf8 = [Text.UTF8Encoding]::new($false)
function Build([string]$source, [string]$output, [string[]]$extra = @()) {
    & cl.exe /nologo /O2 /MD /W4 /WX $source "/Fe:$output" "/Fo:$root/" @extra
    if ($LASTEXITCODE -ne 0) { throw "Compilation failed: $source" }
}
function Run([string]$exe, [int]$code, [string[]]$patterns, [string[]]$arguments = @()) {
    $start = [Diagnostics.ProcessStartInfo]::new($exe)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = Split-Path -Parent $exe
    $start.RedirectStandardError = $true
    $start.StandardErrorEncoding = $utf8
    foreach ($argument in $arguments) { $start.ArgumentList.Add($argument) }
    $process = [Diagnostics.Process]::Start($start)
    $read = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit(15000)) { $process.Kill(); throw "Timed out: $exe" }
    $errorText = $read.GetAwaiter().GetResult()
    if ($process.ExitCode -ne $code) { throw "Expected exit $code, got $($process.ExitCode): $errorText" }
    foreach ($pattern in $patterns) {
        if ($errorText -notmatch $pattern) { throw "Missing pattern '$pattern': $errorText" }
    }
    if ($code -eq 37 -and $errorText.Length -ne 0) { throw "Unexpected success diagnostic: $errorText" }
    Write-Output "PASS exit=$code $exe $arguments"
    $process.Dispose()
}

Push-Location -LiteralPath $root
try {
    $launcher = Join-Path $root 'blackbebe.exe'
    Build $hostSource $launcher @('/link', '/SUBSYSTEM:CONSOLE')
    $good = Join-Path $root 'good.c'
    [IO.File]::WriteAllText($good, '__declspec(dllexport) int blackbebe_run(void) { return 37; }', $utf8)
    $goodDll = Join-Path $root 'good.dll'
    Build $good $goodDll @('/LD')
    $wrong = Join-Path $root 'wrong.c'
    [IO.File]::WriteAllText($wrong, '__declspec(dllexport) int wrong_export(void) { return 0; }', $utf8)
    $wrongDll = Join-Path $root 'wrong.dll'
    Build $wrong $wrongDll @('/LD')
    $initFailure = Join-Path $root 'init_failure.c'
    [IO.File]::WriteAllText($initFailure, @'
#include <windows.h>
__declspec(dllexport) int blackbebe_run(void) { return 37; }
BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved) {
    (void)instance;
    (void)reserved;
    return reason != DLL_PROCESS_ATTACH;
}
'@, $utf8)
    $initFailureDll = Join-Path $root 'init_failure.dll'
    Build $initFailure $initFailureDll @('/LD', '/link', '/MACHINE:X64')
    $dependency = Join-Path $root 'dependency.c'
    [IO.File]::WriteAllText($dependency, '__declspec(dllexport) int dependency(void) { return 37; }', $utf8)
    Build $dependency (Join-Path $root 'startup_dependency.dll') @('/LD')
    $dependent = Join-Path $root 'dependent.c'
    [IO.File]::WriteAllText($dependent, '__declspec(dllimport) int dependency(void); __declspec(dllexport) int blackbebe_run(void) { return dependency(); }', $utf8)
    $dependentDll = Join-Path $root 'dependent.dll'
    Build $dependent $dependentDll @('/LD', '/link', (Join-Path $root 'startup_dependency.lib'))

    foreach ($case in @('missing', 'dependency', 'architecture', 'dependency-architecture', 'invalid', 'initialization', 'export', 'valid', 'valid-dependency')) {
        # Non-ASCII characters and spaces in every executable and DLL path.
        $directory = (New-Item -ItemType Directory -Path (Join-Path $root "$case space é 漢")).FullName
        $exe = Join-Path $directory 'blackbebe.exe'
        $dll = Join-Path $directory 'blackbebe_core.dll'
        Copy-Item -LiteralPath $launcher -Destination $exe
        switch ($case) {
            'missing' { Run $exe 91 @('Failed to load blackbebe_core.dll', 'Windows error 126:', [regex]::Escape($dll)) }
            'dependency' {
                Copy-Item -LiteralPath $dependentDll -Destination $dll
                Run $exe 91 @('Failed to load', 'dependency', 'Windows error 126:', [regex]::Escape($dll))
            }
            'architecture' {
                # A synthetic PE with an incompatible Machine value; no SDK DLL needed.
                $bytes = [IO.File]::ReadAllBytes($goodDll)
                $pe = [BitConverter]::ToInt32($bytes, 0x3c)
                $bytes[$pe + 4] = 0x64; $bytes[$pe + 5] = 0xaa # ARM64
                [IO.File]::WriteAllBytes($dll, $bytes)
                Run $exe 91 @('Failed to load', 'Windows error 193:', [regex]::Escape($dll))
            }
            'export' {
                Copy-Item -LiteralPath $wrongDll -Destination $dll
                Run $exe 92 @('Failed to find export blackbebe_run', 'Windows error 127:', [regex]::Escape($dll))
            }
            'invalid' {
                [IO.File]::WriteAllText($dll, 'Synthetic invalid DLL: this is not a PE image.', $utf8)
                Run $exe 91 @('Failed to load blackbebe_core.dll', 'Windows error 193: .*not a valid Win32 application\.', [regex]::Escape($dll))
            }
            'initialization' {
                Copy-Item -LiteralPath $initFailureDll -Destination $dll
                Run $exe 91 @('Failed to load blackbebe_core.dll', 'Windows error 1114: A dynamic link library \(DLL\) initialization routine failed\.', [regex]::Escape($dll))
            }
            'dependency-architecture' {
                Copy-Item -LiteralPath $dependentDll -Destination $dll
                $bytes = [IO.File]::ReadAllBytes((Join-Path $root 'startup_dependency.dll'))
                $pe = [BitConverter]::ToInt32($bytes, 0x3c)
                $bytes[$pe + 4] = 0x64; $bytes[$pe + 5] = 0xaa
                [IO.File]::WriteAllBytes((Join-Path $directory 'startup_dependency.dll'), $bytes)
                Run $exe 91 @('Failed to load', 'Windows error 193:', [regex]::Escape($dll))
            }
            'valid' { Copy-Item -LiteralPath $goodDll -Destination $dll; Run $exe 37 @() }
            'valid-dependency' {
                Copy-Item -LiteralPath $dependentDll -Destination $dll
                Copy-Item -LiteralPath (Join-Path $root 'startup_dependency.dll') -Destination $directory
                Run $exe 37 @()
            }
        }
    }

    # Include the actual production source; only the module-path API is fault-injected.
    $harness = Join-Path $root 'faults.c'
    $include = $hostSource.Replace('\', '/')
    $harnessText = @"
#include <windows.h>
#include <wchar.h>
static int fault;
static DWORD module_path(HMODULE module, LPWSTR path, DWORD size) {
    if (fault == 1) { SetLastError(ERROR_ACCESS_DENIED); return 0; }
    if (fault == 2) { SetLastError(ERROR_INSUFFICIENT_BUFFER); return size; }
    if (fault == 3) {
        for (DWORD i = 0; i < size - 2; i++) path[i] = L'x';
        path[size - 2] = L'\\'; path[size - 1] = 0; return size - 1;
    }
    return GetModuleFileNameW(module, path, size);
}
#define GetModuleFileNameW module_path
#define wmain launcher_main
#include "$include"
#undef wmain
int wmain(int argc, wchar_t **argv) {
    if (argc != 2) return 1;
    if (wcscmp(argv[1], L"english") == 0) {
        SetThreadUILanguage(MAKELANGID(LANG_SPANISH, SUBLANG_SPANISH_MODERN));
        report_error(L"Synthetic failure", NULL, ERROR_MOD_NOT_FOUND); return 91;
    }
    if (wcscmp(argv[1], L"fallback") == 0) { report_error(L"Synthetic failure", NULL, 0x20000001); return 91; }
    if (wcscmp(argv[1], L"tls") == 0) { _tls_index = 1; return launcher_main(); }
    fault = argv[1][0] - L'0';
    return launcher_main();
}
"@
    [IO.File]::WriteAllText($harness, $harnessText, $utf8)
    $faultExe = Join-Path $root 'faults.exe'
    Build $harness $faultExe @('/link', '/SUBSYSTEM:CONSOLE')
    Run $faultExe 91 @('Windows error 126: (The specified module could not be found\.|No system error description is available\.)') @('english')
    Run $faultExe 91 @('Windows error 536870913: No system error description is available.') @('fallback')
    Run $faultExe 90 @('TLS index must be zero') @('tls')
    Run $faultExe 91 @('Failed to determine the launcher path', 'Windows error 5:') @('1')
    Run $faultExe 91 @('Failed to determine the launcher path', 'Windows error 122:') @('2')
    Run $faultExe 91 @('Core DLL path exceeds', 'Windows error 122:') @('3')
    Write-Output "15 startup scenarios passed. Fixtures retained in $root"
} finally { Pop-Location }
