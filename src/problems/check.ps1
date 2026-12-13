# Crud-Code's PowerShell check (show_problems). $Path and $Mode are set ahead of this. It never runs
# the script, and knows nothing itself: 'parse' has PowerShell parse it and find its commands
# (loading the modules they're in, to know their parameters); 'analyze' asks PSScriptAnalyzer;
# 'graph' asks the Graph module's Find-MgGraphCommand what its Graph commands need, and reads
# what Connect-MgGraph asks for. It writes one line: a mark, then JSON. (Full names only: on Linux
# `sort` and the like are programs.)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$WarningPreference = 'SilentlyContinue'
$InformationPreference = 'SilentlyContinue'
$out = [ordered]@{}
function Out-Found { [Console]::Out.WriteLine("`u{1}CRUD-JSON " + ($out | ConvertTo-Json -Depth 8 -Compress)) }
$L = 'System.Management.Automation.Language'

try {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { $out.missing = $true; Out-Found; return }
    $Path = (Resolve-Path -LiteralPath $Path).ProviderPath
    $out.pwsh = "$($PSVersionTable.PSVersion)"

    if ($Mode -eq 'analyze') {
        $sa = Get-Module -ListAvailable -Name PSScriptAnalyzer | Sort-Object Version -Descending | Select-Object -First 1
        if (-not $sa) { $out.absent = $true; Out-Found; return }
        Import-Module $sa.Path
        $out.version = "$($sa.Version)"
        # Its settings, if the project has them (the nearest folder up, not past the repository).
        $opts = @{ Path = $Path }
        $d = Split-Path -Parent $Path
        while ($d) {
            $f = Join-Path $d 'PSScriptAnalyzerSettings.psd1'
            if (Test-Path -LiteralPath $f) { $opts.Settings = $f; $out.settings = $f; break }
            $up = Split-Path -Parent $d
            if ((Test-Path -LiteralPath (Join-Path $d '.git')) -or -not $up -or $up -eq $d) { break }
            $d = $up
        }
        $out.found = @(Invoke-ScriptAnalyzer @opts -ErrorAction SilentlyContinue | ForEach-Object {
                $fix = $_.SuggestedCorrections | Select-Object -First 1
                [ordered]@{
                    rule = $_.RuleName; sev = "$($_.Severity)"; msg = $_.Message
                    line = $_.Extent.StartLineNumber; col = $_.Extent.StartColumnNumber
                    end_line = $_.Extent.EndLineNumber; end_col = $_.Extent.EndColumnNumber
                    fix = if ($fix) { "$($fix.Text)" } else { $null }
                }
            })
        Out-Found
        return
    }

    $tokens = $null; $errs = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$tokens, [ref]$errs)
    $calls = @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true))
    # Strings in an expression; a variable: what it was set to in the script.
    function Get-Strings($e) {
        if ($null -eq $e) { return @() }
        try { return @($e.SafeGetValue() | ForEach-Object { "$_" }) } catch { }
        if ($e -is [System.Management.Automation.Language.VariableExpressionAst]) {
            $name = $e.VariablePath.UserPath
            $set = $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.AssignmentStatementAst] -and $n.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and $n.Left.VariablePath.UserPath -eq $name }, $true) |
                Where-Object { $_.Extent.StartOffset -lt $e.Extent.StartOffset } | Select-Object -Last 1
            if ($set) { $e = $set.Right } else { return @() }
        }
        return @($e.FindAll({ param($n) $n -is [System.Management.Automation.Language.StringConstantExpressionAst] }, $true) | ForEach-Object { $_.Value })
    }
    # A parameter's argument: -Name:value, or the element after it.
    function Get-Argument($c, [string]$want) {
        $els = $c.CommandElements
        for ($i = 1; $i -lt $els.Count; $i++) {
            $e = $els[$i]
            if ($e -is [System.Management.Automation.Language.CommandParameterAst] -and $e.ParameterName.Length -ge 2 -and $want.StartsWith($e.ParameterName, 'OrdinalIgnoreCase')) {
                if ($e.Argument) { return $e.Argument }
                if ($i + 1 -lt $els.Count -and $els[$i + 1] -isnot [System.Management.Automation.Language.CommandParameterAst]) { return $els[$i + 1] }
            }
        }
        return $null
    }

    if ($Mode -eq 'graph') {
        $out.connects = @(foreach ($c in ($calls | Where-Object { $_.GetCommandName() -eq 'Connect-MgGraph' })) {
                $used = @($c.CommandElements | Where-Object { $_ -is [System.Management.Automation.Language.CommandParameterAst] } | ForEach-Object ParameterName)
                $scopes = Get-Argument $c 'Scopes'
                [ordered]@{
                    line = $c.Extent.StartLineNumber; used = $used; has_scopes = [bool]$scopes
                    scopes = @(Get-Strings $scopes | ForEach-Object { $_ -split '[,\s]+' } | Where-Object { $_ })
                }
            })
        $names = @($calls | ForEach-Object { $_.GetCommandName() } | Where-Object { $_ -match '^[A-Za-z]+-Mg' -and $_ -notin 'Connect-MgGraph', 'Disconnect-MgGraph' } | Select-Object -Unique)
        $out.calls = @(foreach ($c in $calls) {
                $n = $c.GetCommandName()
                if ($n -notin $names) { continue }
                [ordered]@{ name = $n; line = $c.Extent.StartLineNumber; col = $c.Extent.StartColumnNumber
                    used = @($c.CommandElements | Where-Object { $_ -is [System.Management.Automation.Language.CommandParameterAst] } | ForEach-Object ParameterName) }
            })
        if (-not $names) { Out-Found; return }
        if (-not (Get-Command Find-MgGraphCommand -ErrorAction SilentlyContinue)) { $out.absent = $true; Out-Found; return }
        $re = '^(' + (($names | ForEach-Object { [regex]::Escape($_) }) -join '|') + ')$'
        $fe = $null
        $out.found = @(Find-MgGraphCommand -Command $re -ErrorAction SilentlyContinue -ErrorVariable fe | ForEach-Object {
                [ordered]@{
                    command = $_.Command; uri = $_.URI; method = $_.Method; api = $_.APIVersion
                    perms = @($_.Permissions | ForEach-Object { [ordered]@{ name = $_.Name; type = "$($_.PermissionType)"; least = [bool]$_.IsLeastPrivilege; admin = [bool]$_.IsAdmin } })
                }
            })
        # Nothing found, and it said why: it failed (not "nothing's listed").
        if (-not $out.found.Count -and $fe) {
            $e = $fe[0].Exception
            while ($e.InnerException) { $e = $e.InnerException }
            $out.failed = "Find-MgGraphCommand failed: $($e.Message)"
        }
        Out-Found
        return
    }

    $out.parse = @($errs | ForEach-Object {
            [ordered]@{ id = $_.ErrorId; msg = $_.Message; line = $_.Extent.StartLineNumber; col = $_.Extent.StartColumnNumber; end_line = $_.Extent.EndLineNumber; end_col = $_.Extent.EndColumnNumber }
        })
    if ((Get-Item -LiteralPath $Path).Length -le 2MB) { $out.source = [System.IO.File]::ReadAllText($Path) }

    # What the script makes itself: its functions, and aliases it sets.
    $local = @{}
    $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true) | ForEach-Object { $local[$_.Name] = $true }
    $dynamic = [System.Collections.Generic.List[string]]::new()
    $here = Split-Path -Parent $Path
    foreach ($c in $calls) {
        $name = $c.GetCommandName()
        if ($c.InvocationOperator -eq 'Dot' -or ($name -and $name -match '\.ps1$')) {
            # A file dot-sourced: its functions are the script's (read, not run).
            $p = if ($name) { $name } else { "$($c.CommandElements[0].Extent.Text)".Trim('"', "'") }
            $p = $p -replace '\$PSScriptRoot', $here -replace '\$\{PSScriptRoot\}', $here
            if ($p -notmatch '^[\\/]' -and $p -notmatch '^[A-Za-z]:') { $p = Join-Path $here $p }
            if ($p -notmatch '\$' -and (Test-Path -LiteralPath $p -PathType Leaf)) {
                $more = [System.Management.Automation.Language.Parser]::ParseFile($p, [ref]$null, [ref]$null)
                $more.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true) | ForEach-Object { $local[$_.Name] = $true }
            } else { $dynamic.Add('dot-source') }
            continue
        }
        if (-not $name) { continue }
        if ($name -in 'Set-Alias', 'New-Alias') {
            $n = Get-Strings (Get-Argument $c 'Name')
            if (-not $n -and $c.CommandElements.Count -gt 1) { $n = Get-Strings $c.CommandElements[1] }
            $n | ForEach-Object { $local[$_] = $true }
        }
        if ($name -eq 'Import-Module') {
            $m = Get-Argument $c 'Name'
            if (-not $m -and $c.CommandElements.Count -gt 1) { $m = $c.CommandElements[1] }
            foreach ($s in (Get-Strings $m)) {
                if ($s -match '[\\/]|\.psm?1$|\.psd1$') {
                    $p = $s -replace '\$PSScriptRoot', $here
                    if ($p -notmatch '^[\\/]' -and $p -notmatch '^[A-Za-z]:') { $p = Join-Path $here $p }
                    $files = @()
                    if (Test-Path -LiteralPath $p -PathType Container) { $files = Get-ChildItem -LiteralPath $p -Filter *.psm1 -File | ForEach-Object FullName }
                    elseif ($p -match '\.psd1$' -and (Test-Path -LiteralPath $p)) {
                        $mf = Import-PowerShellDataFile -LiteralPath $p
                        @($mf.FunctionsToExport) + @($mf.AliasesToExport) + @($mf.CmdletsToExport) | Where-Object { $_ -and $_ -notmatch '\*' } | ForEach-Object { $local[$_] = $true }
                        if ($mf.RootModule) { $files = @(Join-Path (Split-Path -Parent $p) $mf.RootModule) }
                    } elseif (Test-Path -LiteralPath $p) { $files = @($p) }
                    else { $dynamic.Add('Import-Module') }
                    foreach ($f in $files) {
                        if (Test-Path -LiteralPath $f -PathType Leaf) {
                            ([System.Management.Automation.Language.Parser]::ParseFile($f, [ref]$null, [ref]$null)).FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true) | ForEach-Object { $local[$_.Name] = $true }
                        }
                    }
                }
            }
        }
        # A session connected or imported: commands can be made then (as Exchange Online's are).
        if ($name -eq 'Import-PSSession' -or ($name -like 'Connect-*' -and $name -ne 'Connect-MgGraph')) { $dynamic.Add($name) }
    }

    # Each command: where it's from, and its parameters (the module loaded, as running it would).
    $known = @{}
    $out.commands = @(foreach ($c in $calls) {
            $name = $c.GetCommandName()
            if (-not $name -or $c.InvocationOperator -eq 'Dot' -or $name -match '[\\/]' -or $name -match '\.(ps1|psm1|psd1|exe|sh|cmd|bat|py)$') { continue }
            if (-not $known.ContainsKey($name)) {
                $info = [ordered]@{ kind = $null }
                if ($local.ContainsKey($name)) { $info.kind = 'local' }
                else {
                    try {
                        $cmd = Get-Command -Name ([System.Management.Automation.WildcardPattern]::Escape($name)) -ErrorAction Stop | Select-Object -First 1
                        if ($cmd.CommandType -eq 'Alias' -and $cmd.ResolvedCommand) { $cmd = $cmd.ResolvedCommand }
                        $info.kind = "$($cmd.CommandType)"
                        $info.module = $cmd.Source
                        $info.version = "$($cmd.Version)"
                        if ($cmd.CommandType -in 'Cmdlet', 'Function', 'Filter') {
                            $params = @{}
                            foreach ($p in $cmd.Parameters.Values) { $params[$p.Name] = $p.Name; foreach ($a in $p.Aliases) { $params[$a] = $p.Name } }
                            $info.params = $params
                            $info.dynamic = ($cmd.CommandType -eq 'Cmdlet' -and $cmd.ImplementingType -and [System.Management.Automation.IDynamicParameters].IsAssignableFrom($cmd.ImplementingType)) -or
                                ($cmd.CommandType -ne 'Cmdlet' -and $cmd.ScriptBlock -and $cmd.ScriptBlock.Ast -and $cmd.ScriptBlock.Ast.Body.DynamicParamBlock)
                        }
                    } catch [System.Management.Automation.CommandNotFoundException] {
                        $info.kind = 'missing'
                    } catch {
                        $info.kind = 'unloadable'
                        $info.why = "$($_.Exception.Message)".Split("`n")[0]
                    }
                }
                $known[$name] = $info
            }
            $info = $known[$name]
            $used = @(); $bad = @()
            foreach ($e in $c.CommandElements) {
                if ($e -isnot [System.Management.Automation.Language.CommandParameterAst]) { continue }
                $pn = $e.ParameterName
                $used += $pn
                if (-not $info.params -or -not $pn) { continue }
                if ($info.params.ContainsKey($pn)) { continue }
                $hits = @($info.params.Keys | Where-Object { $_.StartsWith($pn, 'OrdinalIgnoreCase') } | ForEach-Object { $info.params[$_] } | Select-Object -Unique)
                if ($hits.Count -eq 1) { continue }
                $bad += [ordered]@{ name = $pn; line = $e.Extent.StartLineNumber; col = $e.Extent.StartColumnNumber; len = $e.Extent.Text.Length; matches = $hits }
            }
            [ordered]@{
                name = $name; line = $c.Extent.StartLineNumber; col = $c.Extent.StartColumnNumber; len = $c.CommandElements[0].Extent.Text.Length
                kind = $info.kind; module = $info.module; version = $info.version; why = $info.why; dynamic = [bool]$info.dynamic
                used = $used; bad = $bad
                splat = [bool]($c.CommandElements | Where-Object { $_ -is [System.Management.Automation.Language.VariableExpressionAst] -and $_.Splatted })
                choices = if ($bad.Count -and $info.params) { @($info.params.Values | Select-Object -Unique) } else { $null }
            }
        })
    $out.dynamic = @($dynamic | Select-Object -Unique)

    Out-Found
} catch {
    $out.failed = "$($_.Exception.Message)"
    Out-Found
}
