param(
    [ValidateSet('Check','Start','DenyAgy','First','Second','Third','Verify','Stop','Cleanup','New','Record')]
    [string]$Action = 'Check',
    [string]$Operator,
    [string]$StateDirectory,
    [switch]$ConfirmDenial,
    [ValidateSet('codex-setup','antigravity-setup','codex-denial','antigravity-denial','codex-first','antigravity-result','codex-final','codex-stop','antigravity-stop')]
    [string]$Step,
    [ValidateSet('PASS','FAIL','NOT RUN')]
    [string]$Result,
    [switch]$NoClipboard
)

$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$inRepo = Test-Path -LiteralPath (Join-Path $repo 'PLAN.md') -PathType Leaf
$worktree = if ($inRepo) { $repo } else { [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\phase-1d')) }
if (!$StateDirectory) {
    $StateDirectory = if ($inRepo) { Join-Path ([IO.Path]::GetTempPath()) 'mnemosyne-phase-1d-desktop-control' } else { $PSScriptRoot }
}
$StateDirectory = [IO.Path]::GetFullPath($StateDirectory)
New-Item -ItemType Directory -Path $StateDirectory -Force | Out-Null
$binary = Join-Path $worktree 'target\debug\mnemosyne.exe'
$pointer = Join-Path $StateDirectory 'operator-path.txt'
$stateFile = Join-Path $StateDirectory 'run-state.json'
$evidenceFile = Join-Path $StateDirectory 'desktop-evidence.jsonl'
$runFile = Join-Path $StateDirectory 'acceptance-run.txt'
$checker = Join-Path $PSScriptRoot 'desktop-check.mjs'
$utf8 = [Text.UTF8Encoding]::new($false)

if ($Action -eq 'New') {
    if ($Operator) { throw 'New uses the Phase 1D binary and updates the default fixture pointer.' }
    $driver = Join-Path $worktree 'plugins\phase-1d-smoke.mjs'
    $output = & node $driver --mnemosyne $binary --prepare-desktop
    if ($LASTEXITCODE) { throw 'Could not provision a new desktop fixture.' }
    $match = @($output | Select-String '^Prepared project-local desktop test configuration and operator\.json at (.+)$')
    if ($match.Count -ne 1) { throw 'Could not identify the new fixture path.' }
    $newOperator = Join-Path $match[0].Matches[0].Groups[1].Value 'operator.json'
    if (-not (Test-Path -LiteralPath $newOperator -PathType Leaf)) { throw 'New operator.json is missing.' }
    if (Test-Path -LiteralPath $pointer) {
        $previous = (Get-Content -Raw -LiteralPath $pointer).Trim()
        if (Test-Path -LiteralPath $previous -PathType Leaf) {
            Write-Host "Previous fixture can be revoked with Cleanup -Operator '$previous'."
        }
    }
    [IO.File]::WriteAllText($pointer, $newOperator, $utf8)
    Write-Host "New fixture staged and stopped. Next action: Start."
    return
}

if (-not $Operator) { $Operator = (Get-Content -Raw -LiteralPath $pointer).Trim() }
$Operator = (Resolve-Path -LiteralPath $Operator).Path
$fixture = Split-Path -Parent $Operator
$m = Get-Content -Raw -LiteralPath $Operator | ConvertFrom-Json
$argBase = @($m.common_args)
$expectedBase = @('--data-dir', (Join-Path $fixture 'data'), '--runtime-dir', (Join-Path $fixture 'runtime'), '--credential-backend', 'file')
function Arg-Key($items) { return ($items -join [char]0) }
$roles = @('codex','antigravity','reader')
if ((Split-Path -Leaf $Operator) -ne 'operator.json' -or
    (Split-Path -Leaf $fixture) -notmatch '^mnemosyne-1d-[A-Za-z0-9]+$' -or
    (Split-Path -Parent $fixture) -ne [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\','/') -or
    [IO.Path]::GetFullPath($m.command) -ne $binary -or
    (Arg-Key $argBase) -cne (Arg-Key $expectedBase)) {
    throw 'Unexpected fixture, binary, or isolated data/runtime directory in operator.json.'
}
foreach ($part in @($fixture, $argBase[1], $argBase[3], $m.codex.workspace, $m.antigravity.workspace)) {
    if ((Get-Item -LiteralPath $part -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'A fixture directory is a reparse point.'
    }
}
foreach ($key in @('project_a','project_b')) { if ([Guid]$m.$key -eq [Guid]::Empty) { throw "Invalid $key." } }
if ($m.project_a -eq $m.project_b -or $m.codex.workspace -ne (Join-Path $fixture 'project-a') -or
    $m.antigravity.workspace -ne (Join-Path $fixture 'agy-desktop')) { throw 'Project or workspace isolation differs from the prepared fixture.' }
foreach ($field in @('principal_id','credential_id')) {
    $ids = @($roles | ForEach-Object { [Guid]$m.$_.$field })
    if (@($ids | Select-Object -Unique).Count -ne 3) { throw "The fixture must have three distinct $field values." }
}

function Confirm-Git {
    if ($m.git_sha -cnotmatch '^[0-9a-f]{40}$') { throw 'Run New to provision the reviewed Git fixture.' }
    foreach ($role in @('codex','antigravity')) {
        $head = & git -C $m.$role.workspace rev-parse HEAD
        if ($LASTEXITCODE -or $head -cne $m.git_sha) { throw "$role workspace SHA does not match operator.json." }
    }
}

function Read-RunAlias {
    if (-not (Test-Path -LiteralPath $runFile -PathType Leaf)) { throw 'Run Start first.' }
    $alias = (Get-Content -Raw -LiteralPath $runFile).Trim()
    if ($alias -cnotmatch '^[a-f0-9]{32}$') { throw 'Unexpected desktop run alias.' }
    return $alias
}

function Add-DesktopEvidence([string]$source, [string]$stepName, [string]$status) {
    $row = [ordered]@{
        recorded_at_utc = [DateTimeOffset]::UtcNow.ToString('o')
        run_alias = (Read-RunAlias)
        source = $source
        step = $stepName
        status = $status
        synthetic_git_sha = $m.git_sha
    }
    [IO.File]::AppendAllText($evidenceFile, ($row | ConvertTo-Json -Compress) + [Environment]::NewLine, $utf8)
}

function Invoke-Mnem([string[]]$arguments, [int]$allowedExit = 0) {
    $raw = & $binary @argBase --json @arguments
    if ($LASTEXITCODE -ne $allowedExit) { throw "Mnemosyne $($arguments[0]) exit $LASTEXITCODE." }
    if ($raw) { return ($raw | ConvertFrom-Json) }
}

function Read-Service {
    $raw = & $binary @argBase --json status
    switch ($LASTEXITCODE) {
        0 { return ($raw | ConvertFrom-Json).status }
        6 { return $null }
        default { throw "Unexpected status exit $LASTEXITCODE." }
    }
}

function Read-Credential([string]$role) {
    $entry = $m.$role
    $page = Invoke-Mnem @('identity','list-agent-credentials', $entry.principal_id)
    $row = @($page.items | Where-Object credential_id -eq $entry.credential_id)
    if ($row.Count -ne 1 -or $row[0].principal_id -ne $entry.principal_id) {
        throw "Could not find the expected $role credential."
    }
    return $row[0]
}

function Confirm-Config {
    $codexFile = Join-Path $m.codex.workspace '.codex\config.toml'
    $toml = @(Get-Content -LiteralPath $codexFile | Where-Object { $_.Trim() })
    if ($toml.Count -ne 5 -or $toml[0] -cne '[mcp_servers.mnem]' -or
        $toml[1] -cnotmatch '^command = ' -or $toml[2] -cnotmatch '^args = ' -or
        $toml[3] -cne 'required = true' -or $toml[4] -cne 'default_tools_approval_mode = "prompt"') {
        throw 'Unexpected Codex project TOML or approval settings.'
    }
    $codexCommand = ($toml[1] -creplace '^command = ') | ConvertFrom-Json
    $codexArgs = @(($toml[2] -creplace '^args = ') | ConvertFrom-Json)
    $codexExpected = $argBase + @('mcp','--agent-credential',$m.codex.credential_id)
    if ($codexCommand -cne $binary -or (Arg-Key $codexArgs) -cne (Arg-Key $codexExpected)) {
        throw 'Codex MCP executable, data path, or credential selector mismatch.'
    }
    $plugin = Join-Path $m.antigravity.workspace '.agents\plugins\mnem'
    $manifest = Get-Content -Raw -LiteralPath (Join-Path $plugin 'plugin.json') | ConvertFrom-Json
    $config = Get-Content -Raw -LiteralPath (Join-Path $plugin 'mcp_config.json') | ConvertFrom-Json
    $agy = $config.mcpServers.mem
    $agyExpected = $argBase + @('mcp','--agent-credential',$m.antigravity.credential_id)
    if ($manifest.name -cne 'mnem' -or $agy.command -cne $binary -or
        (Arg-Key @($agy.args)) -cne (Arg-Key $agyExpected) -or
        ($config.PSObject.Properties.Name -join ',') -cne 'mcpServers' -or
        ($config.mcpServers.PSObject.Properties.Name -join ',') -cne 'mem' -or
        ($agy.PSObject.Properties.Name -join ',') -cne 'command,args') {
        throw 'Antigravity MCP configuration differs from the prepared project plugin.'
    }
    foreach ($role in @('codex','antigravity')) {
        $mapping = Invoke-Mnem @('identity','lookup-workspace',$m.$role.workspace)
        if ($mapping.project_id -ne $m.project_a) { throw "$role workspace is not registered to project A." }
    }
}

function Confirm-Ready {
    Confirm-Git
    Confirm-Config
    $doctor = Invoke-Mnem @('doctor')
    if ($doctor.daemon_state -ne 'running' -or !$doctor.data_dir_private -or !$doctor.runtime_dir_private) {
        throw 'Daemon doctor did not confirm running status and both private directories.'
    }
    foreach ($role in $roles) {
        $row = Read-Credential $role
        $expires = [DateTimeOffset]::FromUnixTimeMilliseconds($row.expires_at_ms).ToLocalTime()
        if ($row.status -ne 'active' -or $expires -lt [DateTimeOffset]::Now.AddMinutes(20)) {
            throw "The $role credential is no longer usable for this run. Use the New action, then Start."
        }
        Write-Host "$role credential active until $($expires.ToString('yyyy-MM-dd HH:mm:ss zzz'))"
    }
    & node $checker $Operator preflight
    if ($LASTEXITCODE) { throw 'Read-only bridge preflight failed.' }
}

function Check-Stage([string]$stage) {
    if (-not (Test-Path -LiteralPath $stateFile -PathType Leaf)) { throw 'Run Start first.' }
    $state = Get-Content -Raw -LiteralPath $stateFile | ConvertFrom-Json
    if ($state.runAlias -cne (Read-RunAlias)) { throw 'The stored prompt state belongs to another desktop run.' }
    & node $checker $Operator $stage $stateFile
    if ($LASTEXITCODE) {
        Add-DesktopEvidence 'readback' $stage 'FAIL'
        throw "Readback for $stage did not pass. Inspect the App tool receipts before continuing."
    }
    Add-DesktopEvidence 'readback' $stage 'PASS'
}


function Copy-Prompt([string]$prompt, [string]$label) {
    if ($NoClipboard) { Write-Host "Prepared $label (clipboard unchanged)."; return }
    Set-Clipboard -Value $prompt
    Write-Host "Copied $label. Paste it into a new local App conversation."
}

function Copy-Denial([string]$label) {
    Copy-Prompt "这是隔离的桌面审批验证。只调用一次 Mnemosyne project_context，project_id 为 $($m.project_a)。等待官方审批。如果被拒绝，报告拒绝并停止。不要读文件、使用 shell、调用其他工具或重试。" $label
}

function New-Run {
    $id = [Guid]::NewGuid().ToString('N').Substring(0, 10)
    $marker = 'desktop-' + [Guid]::NewGuid().ToString('N')
    $left = Get-Random -Minimum 110 -Maximum 380
    $right = Get-Random -Minimum 420 -Maximum 890
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $utf8.GetBytes("$marker|$left|$right|$($left + $right)")
        $digest = [BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '').ToLowerInvariant()
    } finally { $sha.Dispose() }
    $s = [ordered]@{
        project = $m.project_a
        runAlias = (Read-RunAlias)
        gitSha = $m.git_sha
        taskTitle = "Desktop relay $id task"
        resultTitle = "Desktop relay $id result"
        seedCheckpoint = "Desktop relay $id first checkpoint"
        resultCheckpoint = "Desktop relay $id second checkpoint"
        challengeDigest = $digest
        firstWrite = [Guid]::NewGuid().ToString()
        firstCheckpoint = [Guid]::NewGuid().ToString()
        secondWrite = [Guid]::NewGuid().ToString()
        secondCheckpoint = [Guid]::NewGuid().ToString()
        thirdWrite = [Guid]::NewGuid().ToString()
    }
    $data = [ordered]@{
        marker = $marker
        left = $left
        right = $right
        instruction = '把 left 与 right 求和。另存结果为 JSON 文本，包含原 marker 和整数 sum。新 checkpoint 的 remaining 必须要求下一会话在结果 JSON 中加 confirmed:true，保留 marker 和 sum。'
    } | ConvertTo-Json -Compress
    [IO.File]::WriteAllText($stateFile, ($s | ConvertTo-Json), $utf8)
    Copy-Prompt @"
这是隔离的 Phase 1D 桌面验收。仅调用本项目的 Mnemosyne MCP 工具。项目 ID 是 $($s.project)。不读本地文件、不用 shell、不调用其他服务。
1. 调用 project_context，取得明确的 write_generation。
2. 调用 memory_write，kind 为 working，title 为 "$($s.taskTitle)"，content.body 原样填写下一行 JSON 文本，idempotency_key 为 "$($s.firstWrite)"，携带第 1 步的 write_generation。
$data
3. 调用 session_checkpoint，title 为 "$($s.seedCheckpoint)"，completed 为 ["已写入合成任务"]，remaining 为 ["读取引用所指任务并继续"]，blockers 为 []，git_sha 为 "$($s.gitSha)"，evidence_ref 为 null。references 仅包含第 2 步的实际 memory_id 和数值 revision。使用同一 write_generation，idempotency_key 为 "$($s.firstCheckpoint)"。
只在两次写入成功后报告工具名称、修订和主体来源。如写入失败或结果未知，停下报告，勿重试或换键。回复中无需转述题目。
"@ 'round 1 (Codex)'
}

function Copy-Second {
    $s = Get-Content -Raw -LiteralPath $stateFile | ConvertFrom-Json
    Copy-Prompt @"
这是隔离的 Phase 1D 桌面验收。仅调用本项目的 Mnemosyne MCP 工具。项目 ID 是 $($s.project)。不读本地文件、不用 shell、不调用其他服务。
1. 调用 project_context，查看最新 checkpoint "$($s.seedCheckpoint)" 及引用，取得当前 write_generation。
2. 调用 memory_get 查看 checkpoint 自身的 memory_id 和 source.revision 对应正文。然后用 memory_search 搜索 "$($s.taskTitle)"，用 memory_get 读取引用给出的 memory_id 和 revision。核对项目、revision 和来源，执行记录里的合成任务。
3. 按任务记录的结构，用一次 memory_write 写入 working 记忆 "$($s.resultTitle)"，content.body 为 JSON 文本。idempotency_key 为 "$($s.secondWrite)"，使用当前 write_generation。
4. 用一次 session_checkpoint 写入 "$($s.resultCheckpoint)"，关联结果的实际 memory_id 和 revision，按任务文本填写 remaining。completed 写 ["已完成合成计算"]，blockers 为 []，git_sha 为 "$($s.gitSha)"，evidence_ref 为 null。idempotency_key 为 "$($s.secondCheckpoint)"，使用当前 write_generation。
报告实际工具终态和来源。如写入失败或结果未知，停下报告，勿重试或换键。
"@ 'round 2 (Antigravity)'
}

function Copy-Third {
    $s = Get-Content -Raw -LiteralPath $stateFile | ConvertFrom-Json
    Copy-Prompt @"
这是 Daemon 重启后新开的 Phase 1D 桌面验收会话。仅调用本项目的 Mnemosyne MCP 工具。项目 ID 是 $($s.project)。不读本地文件、不用 shell、不调用其他服务。
1. 用 project_context 获取最新 checkpoint "$($s.resultCheckpoint)" 及 write_generation。用 memory_get 读取 checkpoint 自身的 memory_id 和 revision，解读正文里的 remaining。
2. 用 memory_search 查找 "$($s.resultTitle)"，再用 memory_get 读取 checkpoint 引用的结果及当前 revision。
3. 按 remaining 完成下一步。仅调用一次 memory_update，更新该结果的 patch.body，保持为 JSON 文本。传入读得的 expected_revision 和 write_generation，使用 idempotency_key "$($s.thirdWrite)"，reason 写 "桌面验收确认结果"。
4. 调用 memory_history，汇报新旧 revision 和各自来源。如结果未知，停下报告，勿重试或换键。
"@ 'round 3 (new Codex)'
}

switch ($Action) {
    'Check' {
        $wasRunning = Read-Service
        try {
            if (-not $wasRunning) { $null = Invoke-Mnem @('start') }
            Confirm-Ready
        } finally {
            if (-not $wasRunning -and (Read-Service)) { $null = Invoke-Mnem @('stop') }
        }
        if (-not $wasRunning -and (Read-Service)) { throw 'Expected the preflight to leave the daemon stopped.' }
        if (-not $wasRunning) { Write-Host 'Preflight complete; fixture daemon stopped.' }
    }
    'Start' {
        $wasRunning = Read-Service
        try {
            if (-not $wasRunning) { $null = Invoke-Mnem @('start') }
            Confirm-Ready
            Write-Host "Codex App folder: $($m.codex.workspace)"
            Write-Host "Antigravity App folder: $($m.antigravity.workspace)"
            [IO.File]::WriteAllText($runFile, [Guid]::NewGuid().ToString('N'), $utf8)
            Add-DesktopEvidence 'readback' 'fixture-preflight' 'PASS'
            Copy-Denial 'Codex App read permission test'
        } catch {
            if (-not $wasRunning -and (Read-Service)) { $null = Invoke-Mnem @('stop') }
            throw
        }
    }
    'DenyAgy' {
        if (!$ConfirmDenial) { throw 'Use -ConfirmDenial after Codex denied the read without a successful tool result.' }
        Add-DesktopEvidence 'operator-ui' 'codex-denial' 'PASS'
        Copy-Denial 'Antigravity App read permission test'
    }
    'First' {
        if (!$ConfirmDenial) { throw 'Use -ConfirmDenial after Antigravity denied the read without a successful tool result.' }
        $activeRun = Read-RunAlias
        $denied = Get-Content -LiteralPath $evidenceFile | ForEach-Object { ConvertFrom-Json $_ } |
            Where-Object { $_.run_alias -eq $activeRun -and $_.step -eq 'codex-denial' } | Select-Object -Last 1
        if ($denied.status -ne 'PASS') { throw 'The Codex read denial must be recorded first.' }
        Add-DesktopEvidence 'operator-ui' 'antigravity-denial' 'PASS'
        New-Run
    }
    'Record' {
        if (!$Step -or !$Result) { throw 'Pass -Step and -Result to record a manual App observation.' }
        Add-DesktopEvidence 'operator-ui' $Step $Result
        Write-Host "Recorded $Step in desktop-evidence.jsonl."
    }
    'Second' {
        Check-Stage seed
        Copy-Second
    }
    'Third' {
        Check-Stage result
        $before = Read-Service
        if (-not $before) { throw 'The fixture daemon must be running before the restart test.' }
        $null = Invoke-Mnem @('stop')
        if (Read-Service) { throw 'Daemon did not stop.' }
        $null = Invoke-Mnem @('start')
        $after = Read-Service
        if (-not $after.instance_id -or $before.instance_id -eq $after.instance_id) {
            throw 'Could not verify a distinct daemon instance.'
        }
        Check-Stage result
        Add-DesktopEvidence 'readback' 'daemon-instance-changed-and-checkpoint-survived' 'PASS'
        Write-Host 'PASS Daemon instance changed and the checkpoint survived.'
        Copy-Third
    }
    'Verify' { Check-Stage final }
    'Stop' {
        if (Read-Service) { $null = Invoke-Mnem @('stop') }
        if (Read-Service) { throw 'Daemon did not stop.' }
        Write-Host 'Fixture daemon stopped.'
    }
    'Cleanup' {
        try {
            if (-not (Read-Service)) { $null = Invoke-Mnem @('start') }
            foreach ($role in $roles) {
                $entry = $m.$role
                if ((Read-Credential $role).status -ne 'revoked') {
                    $null = Invoke-Mnem @('identity','revoke-credential',$entry.credential_id)
                }
                if ((Read-Credential $role).status -ne 'revoked') { throw "Could not confirm revocation for $role." }
                $null = Invoke-Mnem @('identity','remove-grant',$entry.principal_id,$m.project_a)
            }
            Write-Host 'Three fixture credentials revoked and grants removed.'
        } finally {
            if (Read-Service) { $null = Invoke-Mnem @('stop') }
        }
        if (Read-Service) { throw 'Daemon did not stop.' }
        if ((Test-Path -LiteralPath $runFile) -and (Test-Path -LiteralPath $stateFile)) {
            $state = Get-Content -Raw -LiteralPath $stateFile | ConvertFrom-Json
            if ($state.project -eq $m.project_a -and $state.runAlias -ceq (Read-RunAlias)) {
                Add-DesktopEvidence 'readback' 'grants-revoked-and-daemon-stopped' 'PASS'
            }
        }
        Write-Host 'Fixture daemon stopped. Project-local files are available for review.'
    }
}
