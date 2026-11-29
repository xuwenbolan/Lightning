# release-runner.ps1 [--repo <owner>/<name>]
#
# 发布期间把这台 Windows 11 x64 电脑临时当作 GitHub Actions 的自托管 runner，用来跑
# release.yml 里 Windows 那一路构建，省掉排队等 GitHub Windows runner 的时间。
# PowerShell 7 和 Windows PowerShell 5.1 都能运行：
#
#   pwsh -ExecutionPolicy Bypass -File packaging\runner\release-runner.ps1
#
#   1. 检查前置条件，缺什么就打印怎么装；
#   2. 把最新的 actions/runner 下载到一个新建的临时目录，并用该版本发布说明里公布的
#      SHA-256 校验，不一致就拒绝；
#   3. 注册一个 ephemeral（只跑一个任务）runner，标签只有 lightning-release-win；
#   4. 运行期间把仓库变量 WINDOWS_RUNNER 设为这个标签，release.yml 的 Windows 构建就会派到这里；
#   5. 退出时（正常结束、Ctrl+C 或出错）删除变量、注销 runner、删除整个临时目录。
#
# 任务里的 CARGO_HOME 和 npm 缓存都在临时目录里，退出即删除；只有 rustup 的工具链
# （%USERPROFILE%\.rustup）是共享的，会留在本机。
# 说明见 docs/release-signing-and-homebrew.md「用自己的 Mac / Windows 电脑加速发布」。
#
# 注意：这个文件必须保存为带 BOM 的 UTF-8，Windows PowerShell 5.1 才能正确读出中文。

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

$Repo = 'xuwenbolan/Lightning'
$Label = 'lightning-release-win'
$Variable = 'WINDOWS_RUNNER'
$Platform = 'win-x64'

function Show-Usage {
    Write-Host "用法：release-runner.ps1 [--repo <owner>/<name>]"
    Write-Host ""
    Write-Host "  --repo   要注册 runner 的仓库，默认 $Repo"
}

# 不用 param()：这样 --repo（和 -Repo）都能直接写。
$rest = @($args)
for ($i = 0; $i -lt $rest.Count; $i++) {
    $arg = [string]$rest[$i]
    if ($arg -ieq '--repo' -or $arg -ieq '-repo') {
        if ($i + 1 -ge $rest.Count) { Show-Usage; exit 2 }
        $i++
        $Repo = [string]$rest[$i]
    } elseif ($arg -like '--repo=*') {
        $Repo = $arg.Substring(7)
    } elseif ($arg -ieq '-h' -or $arg -ieq '--help' -or $arg -ieq '-help') {
        Show-Usage; exit 0
    } else {
        Write-Host "未知参数：$arg" -ForegroundColor Red
        Show-Usage
        exit 2
    }
}

function Say([string]$Message) { Write-Host "==> $Message" -ForegroundColor Cyan }
function Warn([string]$Message) { Write-Host "警告：$Message" -ForegroundColor Yellow }
function Fail([string]$Message) { throw "LIGHTNING_RUNNER: $Message" }

# 运行外部命令，返回退出码和标准输出；不让 5.1 把 stderr 当成终止错误。
function Invoke-Native {
    param([string]$File, [string[]]$Arguments)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $File @Arguments 2>$null
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    $text = ''
    if ($null -ne $output) { $text = (@($output) | ForEach-Object { [string]$_ }) -join "`n" }
    return [pscustomobject]@{ Code = $code; Output = $text.Trim() }
}

function Find-Command([string]$Name) {
    $found = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $found) { return $null }
    return $found.Source
}

$work = $null
$gh = $null
$rustupHome = $null
$runnerName = $null
$process = $null
$variableSet = $false
$tauriCache = $null
$tauriCacheExisted = $true
$exitCode = 0

try {
    # -----------------------------------------------------------------------------------
    # 前置条件
    # -----------------------------------------------------------------------------------
    Say '检查前置条件'
    if ($env:OS -ne 'Windows_NT') { Fail '这个脚本只用于 Windows；macOS 请用 release-runner.sh' }
    $arch = $env:PROCESSOR_ARCHITECTURE
    if ($env:PROCESSOR_ARCHITEW6432) { $arch = $env:PROCESSOR_ARCHITEW6432 }
    if ($arch -ne 'AMD64') { Fail "这台电脑不是 x64（${arch}）：release.yml 只构建 x86_64-pc-windows-msvc" }
    if ($Repo -notmatch '^[\w.-]+/[\w.-]+$') { Fail "--repo 应当是 <owner>/<name>，收到的是：$Repo" }

    $missing = New-Object System.Collections.Generic.List[string]
    $gh = Find-Command 'gh'
    if (-not $gh) { $missing.Add('GitHub CLI：winget install --id GitHub.cli，然后 gh auth login') }
    $git = Find-Command 'git'
    $gitBin = $null
    if (-not $git) {
        $missing.Add('Git for Windows（含 Git Bash，工作流用 shell: bash）：winget install --id Git.Git')
    } else {
        # ...\Git\cmd\git.exe 或 ...\Git\bin\git.exe -> ...\Git\bin\bash.exe
        $gitRoot = Split-Path (Split-Path $git -Parent) -Parent
        $candidate = Join-Path $gitRoot 'bin'
        if (Test-Path (Join-Path $candidate 'bash.exe')) {
            $gitBin = $candidate
        } else {
            $missing.Add("Git for Windows 的 bash.exe（在 $candidate 下没找到）：winget install --id Git.Git")
        }
    }
    $rustup = Find-Command 'rustup'
    if (-not $rustup) { $missing.Add('rustup：winget install --id Rustlang.Rustup（工具链由工作流按 rust-toolchain.toml 安装）') }
    if (-not (Find-Command 'pwsh')) { $missing.Add('PowerShell 7（工作流有一步用 shell: pwsh）：winget install --id Microsoft.PowerShell') }

    $pythonOk = $false
    foreach ($name in @('python3', 'python')) {
        $python = Find-Command $name
        if ($python) {
            $version = Invoke-Native $python @('--version')
            if ($version.Code -eq 0 -and $version.Output -match '^Python 3') { $pythonOk = $true; break }
        }
    }
    if (-not $pythonOk) { $missing.Add('Python 3：winget install --id Python.Python.3.12（Microsoft Store 的占位 python3 不算）') }

    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vsPath = ''
    if (Test-Path $vswhere) {
        $vs = Invoke-Native $vswhere @('-products', '*', '-latest', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath')
        $vsPath = $vs.Output
    }
    $sdk = @(Get-ChildItem -Path (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib\*\um\x64\kernel32.lib') -ErrorAction SilentlyContinue)
    if (-not $vsPath -or $sdk.Count -eq 0) {
        $missing.Add('Visual Studio Build Tools 的 C++ 工作负载（MSVC 和 Windows SDK）：winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"')
    }

    if ($missing.Count -gt 0) {
        Write-Host '缺少以下工具，请先安装（装完重新打开终端）：' -ForegroundColor Red
        foreach ($item in $missing) { Write-Host "  - $item" }
        Fail '前置条件不满足'
    }

    $auth = Invoke-Native $gh @('auth', 'status', '--hostname', 'github.com')
    if ($auth.Code -ne 0) { Fail 'gh 还没有登录：运行 gh auth login' }
    $admin = Invoke-Native $gh @('api', "repos/$Repo", '--jq', '.permissions.admin')
    if ($admin.Output -ne 'true') { Fail "当前 gh 账号不是 $Repo 的管理员（注册 runner 和设置仓库变量都需要管理员权限）" }
    $existing = Invoke-Native $gh @('api', "repos/$Repo/actions/variables/$Variable")
    if ($existing.Code -eq 0) {
        Fail "仓库变量 $Variable 已经存在：可能另一个 release-runner 正在运行，或上次被强制终止没能清理。确认没有在运行后删除它：gh variable delete $Variable --repo $Repo"
    }

    $longPaths = Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem' -Name LongPathsEnabled -ErrorAction SilentlyContinue
    if ($null -eq $longPaths -or $longPaths.LongPathsEnabled -ne 1) {
        Warn '系统没有开启长路径支持（LongPathsEnabled）。构建一般不受影响；若遇到路径过长的错误，可用管理员身份运行：New-ItemProperty -Path HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem -Name LongPathsEnabled -Value 1 -PropertyType DWORD -Force'
    }

    $rustupBin = Split-Path $rustup -Parent
    $rustupHome = (Invoke-Native $rustup @('show', 'home')).Output
    if (-not $rustupHome) { Fail 'rustup show home 没有输出' }
    $cargo = Find-Command 'cargo'
    if ($cargo -and ((Split-Path $cargo -Parent) -ne $rustupBin)) {
        Warn "PATH 上的 cargo（${cargo}）不是 rustup 的代理；任务里会把 $rustupBin 放在 PATH 前面"
    }

    # Tauri 把 NSIS 工具下载到 %LOCALAPPDATA%\tauri。这里原本没有的话，结束时一并删除。
    if ($env:LOCALAPPDATA) {
        $tauriCache = Join-Path $env:LOCALAPPDATA 'tauri'
        $tauriCacheExisted = Test-Path $tauriCache
    }

    # -----------------------------------------------------------------------------------
    # 从这里开始改动本机和仓库：finally 里清理
    # -----------------------------------------------------------------------------------
    # 路径尽量短：Cargo 的构建目录很深。
    $work = Join-Path ([System.IO.Path]::GetTempPath()) ('lr-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $work | Out-Null
    Say "临时目录：$work"

    # -----------------------------------------------------------------------------------
    # 下载并校验 actions/runner
    # -----------------------------------------------------------------------------------
    Say '查询 actions/runner 的最新版本'
    $releaseJson = Invoke-Native $gh @('api', 'repos/actions/runner/releases/latest')
    if ($releaseJson.Code -ne 0) { Fail '没能查询 actions/runner 的最新版本' }
    $release = $releaseJson.Output | ConvertFrom-Json
    $version = ([string]$release.tag_name).TrimStart('v')
    $assetName = "actions-runner-$Platform-$version.zip"
    $assets = @($release.assets | Where-Object { $_.name -eq $assetName })
    if ($assets.Count -ne 1) { Fail "actions/runner $version 里没有 $assetName" }
    $url = [string]$assets[0].browser_download_url
    if (-not $url.StartsWith('https://github.com/actions/runner/releases/download/')) { Fail "意外的下载地址：$url" }
    $pattern = '<!--\s*BEGIN SHA ' + [regex]::Escape($Platform) + '\s*-->\s*([0-9a-fA-F]{64})\s*<!--\s*END SHA ' + [regex]::Escape($Platform) + '\s*-->'
    $found = @([regex]::Matches([string]$release.body, $pattern) | ForEach-Object { $_.Groups[1].Value.ToLowerInvariant() } | Select-Object -Unique)
    if ($found.Count -ne 1) { Fail "没能从 actions/runner 的发布说明里读到 $Platform 的 SHA-256" }
    $expected = $found[0]

    $archive = Join-Path $work $assetName
    Say "下载 actions/runner ${version}（${Platform}）"
    try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $archive
    $actual = (Get-FileHash -Algorithm SHA256 -Path $archive).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        Fail "SHA-256 不一致，拒绝使用：发布说明 ${expected}，下载文件 $actual"
    }
    Say "SHA-256 校验通过：$actual"

    $runnerDir = Join-Path $work 'r'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::ExtractToDirectory($archive, $runnerDir)
    Remove-Item -Force $archive

    # -----------------------------------------------------------------------------------
    # 注册 runner
    # -----------------------------------------------------------------------------------
    $runnerName = 'lightning-release-win-' + [guid]::NewGuid().ToString('N').Substring(0, 8)
    Say "向 $Repo 注册 ephemeral runner ${runnerName}（标签 ${Label}）"
    $token = (Invoke-Native $gh @('api', '-X', 'POST', "repos/$Repo/actions/runners/registration-token", '--jq', '.token')).Output
    if (-not $token) { Fail '没能获取 runner 注册令牌' }

    # 任务继承这个进程的 PATH：Git Bash 在最前（工作流的 shell: bash 要找到它，而不是
    # WSL 的 bash.exe），然后是 rustup 的代理。
    $env:PATH = "$gitBin;$rustupBin;$env:PATH"
    $cargoHome = Join-Path $work 'c'
    $npmCache = Join-Path $work 'n'
    New-Item -ItemType Directory -Path $cargoHome, $npmCache | Out-Null
    $env:CARGO_HOME = $cargoHome
    $env:RUSTUP_HOME = $rustupHome
    $env:npm_config_cache = $npmCache

    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    Push-Location $runnerDir
    try {
        & (Join-Path $runnerDir 'config.cmd') --unattended --ephemeral --disableupdate --no-default-labels `
            --url "https://github.com/$Repo" --token $token --name $runnerName --labels $Label `
            --work (Join-Path $work 'w')
        $configCode = $LASTEXITCODE
    } finally {
        Pop-Location
        $ErrorActionPreference = $previous
    }
    $token = $null
    if ($configCode -ne 0) { Fail "runner 注册失败（config.cmd 退出码 ${configCode}）" }

    # runner 启动时读取 .env 并传给每个任务：Cargo 的注册表和源码、npm 的缓存都在临时目录里。
    $envLines = "CARGO_HOME=$cargoHome`r`nRUSTUP_HOME=$rustupHome`r`nnpm_config_cache=$npmCache`r`n"
    $envFile = Join-Path $runnerDir '.env'
    if ((Test-Path $envFile) -and ((Get-Item $envFile).Length -gt 0)) { $envLines = "`r`n" + $envLines }
    [System.IO.File]::AppendAllText($envFile, $envLines, (New-Object System.Text.UTF8Encoding $false))

    $variableSet = $true
    $set = Invoke-Native $gh @('variable', 'set', $Variable, '--repo', $Repo, '--body', $Label)
    if ($set.Code -ne 0) { Fail "没能设置仓库变量 $Variable" }
    Say "已设置仓库变量 $Variable=$Label"

    # -----------------------------------------------------------------------------------
    # 运行：一个任务，然后退出
    # -----------------------------------------------------------------------------------
    $listener = Join-Path $runnerDir 'bin\Runner.Listener.exe'
    $announced = $false
    $runnerCode = 2
    $attempt = 0
    # 退出码 2 表示可重试的错误（例如网络中断），和 run.cmd 一样重新启动。
    while ($runnerCode -eq 2 -and $attempt -lt 5) {
        $attempt++
        $process = Start-Process -FilePath $listener -ArgumentList 'run' -WorkingDirectory $runnerDir -NoNewWindow -PassThru
        $null = $process.Handle  # 否则 5.1 拿不到 ExitCode

        if (-not $announced) {
            Say '等待 runner 上线'
            $online = $false
            for ($n = 0; $n -lt 60 -and -not $process.HasExited; $n++) {
                $list = Invoke-Native $gh @('api', "repos/$Repo/actions/runners?per_page=100")
                if ($list.Code -eq 0) {
                    $mine = @(($list.Output | ConvertFrom-Json).runners | Where-Object { $_.name -eq $runnerName })
                    if ($mine.Count -gt 0 -and $mine[0].status -eq 'online') { $online = $true; break }
                }
                Start-Sleep -Seconds 2
            }
            if (-not $online) { Fail 'runner 没有上线（输出见上）' }
            Say 'runner 已上线。现在推送发布标签，例如：git push origin v<version>'
            Say 'release.yml 的 Windows 构建会在这台电脑上运行；跑完一个任务后本脚本自动清理并退出。'
            Say '不发布了就按 Ctrl+C（已在跑的任务会失败，记得在 Actions 页面取消那次运行）。'
            Write-Host ''
            $announced = $true
        }

        while (-not $process.WaitForExit(1000)) { }
        $runnerCode = $process.ExitCode
        $process = $null
        if ($runnerCode -eq 2) {
            Warn 'runner 遇到可重试的错误，5 秒后重新启动'
            Start-Sleep -Seconds 5
        }
    }
    if ($runnerCode -ne 0) { Fail "runner 以状态 $runnerCode 退出" }
    Say 'runner 已完成任务并退出'
} catch {
    $message = $_.Exception.Message
    if ($message.StartsWith('LIGHTNING_RUNNER: ')) { $message = $message.Substring(18) }
    Write-Host "错误：$message" -ForegroundColor Red
    $exitCode = 1
} finally {
    $ErrorActionPreference = 'Continue'
    Write-Host ''
    Say '清理中'
    if ($null -ne $process -and -not $process.HasExited) {
        Say '停止 runner'
        & taskkill.exe /PID $process.Id /T /F 2>$null | Out-Null
        try { $process.WaitForExit(30000) | Out-Null } catch { }
    }
    if ($variableSet) {
        $null = Invoke-Native $gh @('variable', 'delete', $Variable, '--repo', $Repo)
        $still = Invoke-Native $gh @('api', "repos/$Repo/actions/variables/$Variable")
        if ($still.Code -ne 0) {
            Say "已删除仓库变量 ${Variable}（之后的发布回到 GitHub 的 runner）"
        } else {
            Warn "没能删除仓库变量 ${Variable}，请手动删除：gh variable delete $Variable --repo $Repo"
            $exitCode = 1
        }
    }
    if ($runnerName) {
        $list = Invoke-Native $gh @('api', "repos/$Repo/actions/runners?per_page=100")
        $mine = @()
        if ($list.Code -eq 0) { $mine = @(($list.Output | ConvertFrom-Json).runners | Where-Object { $_.name -eq $runnerName }) }
        if ($list.Code -ne 0) {
            Warn "没能确认 runner $runnerName 是否已注销，请在仓库 Settings > Actions > Runners 中检查"
            $exitCode = 1
        } elseif ($mine.Count -gt 0) {
            $removed = Invoke-Native $gh @('api', '-X', 'DELETE', "repos/$Repo/actions/runners/$($mine[0].id)")
            if ($removed.Code -eq 0) {
                Say "已注销 runner $runnerName"
            } else {
                Warn "没能注销 runner ${runnerName}，请在仓库 Settings > Actions > Runners 中删除"
                $exitCode = 1
            }
        } else {
            Say "仓库中已没有 runner ${runnerName}（ephemeral runner 跑完任务会自行注销）"
        }
    }
    if ($work -and (Test-Path $work)) {
        # 构建进程（如 mspdbsrv.exe）可能还占着文件，多试几次；\\?\ 绕过 MAX_PATH。
        for ($n = 0; $n -lt 5 -and (Test-Path $work); $n++) {
            if ($n -gt 0) { Start-Sleep -Seconds 3 }
            & cmd.exe /d /c "rd /s /q `"\\?\$work`"" 2>$null | Out-Null
        }
        if (Test-Path $work) {
            Warn "没能完全删除临时目录 ${work}，请手动删除"
            $exitCode = 1
        } else {
            Say "已删除临时目录 $work"
        }
    }
    if ($tauriCache -and -not $tauriCacheExisted -and (Test-Path $tauriCache)) {
        & cmd.exe /d /c "rd /s /q `"\\?\$tauriCache`"" 2>$null | Out-Null
        if (Test-Path $tauriCache) { Warn "没能删除 Tauri 下载的工具 $tauriCache" } else { Say "已删除 Tauri 下载的工具 $tauriCache" }
    } elseif ($tauriCache -and $tauriCacheExisted) {
        Say "$tauriCache 在运行前就存在（Tauri 的 NSIS 工具），保持不动"
    }
    if ($exitCode -eq 0) { Say "完成。本机只留下 rustup 的工具链（${rustupHome}）" }
}
exit $exitCode
