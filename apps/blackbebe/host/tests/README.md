# Launcher startup tests

From the repository root, using PowerShell 7 and an installed x64 MSVC toolchain:

```powershell
pwsh -NoProfile -File apps/blackbebe/host/tests/startup.ps1
```

The script compiles the production launcher with `/O2 /MD /W4 /WX` and creates
synthetic DLLs in a new temporary directory. It never uses game or SDK DLLs.
Pass `-OutputDirectory <new-directory>` to choose where fixtures are retained.

Fifteen checks cover missing core and transitive dependencies, incompatible core
and dependency architectures, a missing export, valid core/dependency execution,
system-message formatting fallback, TLS mismatch, and path retrieval/truncation
and suffix-capacity failures, English output with Spanish thread UI language,
an invalid DLL file, and an x64 DLL rejecting process attachment in DllMain.
Paths include spaces and Unicode. Incompatible
architecture fixtures use synthetic x64 DLLs with their PE Machine field changed
to ARM64; they are rejection fixtures, not executable ARM64 programs.

The loader scenarios run the unmodified production launcher. A separate harness
includes the production source to inject path API failures, trigger TLS mismatch,
and exercise the formatting fallback. Redirected stderr is decoded as UTF-8.
System descriptions explicitly request US English, with an English fallback and
numeric error code if unavailable. The language regression accepts either the
English error 126 description or that fallback, never a localized description.

To check console output manually, run the retained executable in
`missing space é 漢/blackbebe.exe` directly from PowerShell. Expect a readable path,
English error text and `$LASTEXITCODE` equal to 91. The automated suite checks
redirected stderr; it does not assert console rendering.

The diagnostic path follows Microsoft's contracts for
[GetLastError](https://learn.microsoft.com/en-us/windows/win32/api/errhandlingapi/nf-errhandlingapi-getlasterror),
[FormatMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-formatmessagew),
and [UTF-8 conversion](https://learn.microsoft.com/en-us/windows/win32/api/stringapiset/nf-stringapiset-widechartomultibyte).
These are Windows desktop launcher tests, not Xbox runtime validation.
