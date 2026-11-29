#!/usr/bin/env bash
# release-runner.sh [--repo <owner>/<name>]
#
# 发布期间把这台 Apple 芯片 Mac 临时当作 GitHub Actions 的自托管 runner，用来跑
# release.yml 里 macOS 那一路构建，省掉排队等 GitHub macOS runner 的时间。
#
#   1. 检查前置条件，缺什么就打印怎么装；
#   2. 把最新的 actions/runner 下载到一个新建的临时目录，并用该版本发布说明里公布的
#      SHA-256 校验，不一致就拒绝；
#   3. 注册一个 ephemeral（只跑一个任务）runner，标签只有 lightning-release-mac；
#   4. 运行期间把仓库变量 MACOS_RUNNER 设为这个标签，release.yml 的 macOS 构建就会派到这里；
#   5. 退出时（正常结束、Ctrl+C 或出错）删除变量、注销 runner、删除整个临时目录。
#
# 任务里的 CARGO_HOME 和 npm 缓存都在临时目录里，退出即删除；只有 rustup 的工具链
# （~/.rustup）是共享的，会留在本机。
# 说明见 docs/release-signing-and-homebrew.md「用自己的 Mac / Windows 电脑加速发布」。
set -euo pipefail

REPO=xuwenbolan/Lightning
LABEL=lightning-release-mac
VARIABLE=MACOS_RUNNER
PLATFORM=osx-arm64

usage() {
  cat <<EOF
用法：$0 [--repo <owner>/<name>]

  --repo   要注册 runner 的仓库，默认 $REPO
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --repo) [ $# -ge 2 ] || { usage >&2; exit 2; }; REPO=$2; shift 2 ;;
    --repo=*) REPO=${1#--repo=}; shift ;;
    -h | --help) usage; exit 0 ;;
    *) echo "未知参数：$1" >&2; usage >&2; exit 2 ;;
  esac
done

say() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m警告：\033[0m%s\n' "$*" >&2; }
die() { printf '\033[1;31m错误：\033[0m%s\n' "$*" >&2; exit 1; }

case "$REPO" in
  */*) ;;
  *) die "--repo 应当是 <owner>/<name>，收到的是：$REPO" ;;
esac

# ---------------------------------------------------------------------------------------
# 前置条件
# ---------------------------------------------------------------------------------------
say "检查前置条件"
[ "$(uname -s)" = Darwin ] || die "这个脚本只用于 macOS；Windows 请用 release-runner.ps1"
[ "$(uname -m)" = arm64 ] || die "这台 Mac 不是 Apple 芯片（arm64）：release.yml 只构建 aarch64-apple-darwin"

missing=()
if ! xcode-select -p > /dev/null 2>&1; then
  missing+=("Xcode 命令行工具：xcode-select --install")
fi
for tool in git python3 curl shasum tar openssl; do
  if ! command -v "$tool" > /dev/null 2>&1; then
    missing+=("$tool：随 Xcode 命令行工具提供，运行 xcode-select --install")
  fi
done
if ! command -v gh > /dev/null 2>&1; then
  missing+=("GitHub CLI：brew install gh，然后 gh auth login")
fi
if ! command -v rustup > /dev/null 2>&1; then
  missing+=("rustup：curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh（工具链由工作流按 rust-toolchain.toml 安装）")
fi
if [ "${#missing[@]}" -gt 0 ]; then
  printf '缺少以下工具，请先安装：\n' >&2
  printf '  - %s\n' "${missing[@]}" >&2
  exit 1
fi

if ! gh auth status --hostname github.com > /dev/null 2>&1; then
  die "gh 还没有登录：运行 gh auth login"
fi
admin="$(gh api "repos/$REPO" --jq .permissions.admin 2> /dev/null || true)"
[ "$admin" = true ] || die "当前 gh 账号不是 $REPO 的管理员（注册 runner 和设置仓库变量都需要管理员权限）"

if gh api "repos/$REPO/actions/variables/$VARIABLE" > /dev/null 2>&1; then
  die "仓库变量 $VARIABLE 已经存在：可能另一个 release-runner 正在运行，或上次被强制终止没能清理。
确认没有在运行后删除它：gh variable delete $VARIABLE --repo $REPO"
fi

rustup_bin="$(cd "$(dirname "$(command -v rustup)")" && pwd)"
rustup_home="$(rustup show home)"
cargo_path="$(command -v cargo || true)"
if [ -n "$cargo_path" ] && [ "$(cd "$(dirname "$cargo_path")" && pwd)" != "$rustup_bin" ]; then
  warn "PATH 上的 cargo（$cargo_path）不是 rustup 的代理；任务里会把 $rustup_bin 放在 PATH 最前面"
fi

# ---------------------------------------------------------------------------------------
# 从这里开始改动本机和仓库：任何退出都先清理
# ---------------------------------------------------------------------------------------
work=""
runner_name=""
runner_pid=""
tail_pid=""
variable_set=false

cleanup() {
  local status=$?
  trap - EXIT INT TERM HUP
  set +e
  echo
  say "清理中"
  if [ -n "$runner_pid" ] && kill -0 "$runner_pid" 2> /dev/null; then
    say "停止 runner"
    kill -TERM -- "-$runner_pid" 2> /dev/null || kill -TERM "$runner_pid" 2> /dev/null
    for _ in $(seq 1 30); do
      kill -0 "$runner_pid" 2> /dev/null || break
      sleep 1
    done
    kill -KILL -- "-$runner_pid" 2> /dev/null
    wait "$runner_pid" 2> /dev/null
  fi
  if [ -n "$tail_pid" ]; then
    kill "$tail_pid" 2> /dev/null
    wait "$tail_pid" 2> /dev/null
  fi
  if [ "$variable_set" = true ]; then
    if gh variable delete "$VARIABLE" --repo "$REPO" > /dev/null 2>&1 \
        || ! gh api "repos/$REPO/actions/variables/$VARIABLE" > /dev/null 2>&1; then
      say "已删除仓库变量 $VARIABLE（之后的发布回到 GitHub 的 runner）"
    else
      warn "没能删除仓库变量 $VARIABLE，请手动删除：gh variable delete $VARIABLE --repo $REPO"
      status=1
    fi
  fi
  if [ -n "$runner_name" ]; then
    local id
    id="$(gh api "repos/$REPO/actions/runners?per_page=100" --paginate \
      --jq ".runners[] | select(.name == \"$runner_name\") | .id" 2> /dev/null | head -n 1)"
    if [ -n "$id" ]; then
      if gh api -X DELETE "repos/$REPO/actions/runners/$id" > /dev/null 2>&1; then
        say "已注销 runner $runner_name"
      else
        warn "没能注销 runner $runner_name，请在仓库 Settings > Actions > Runners 中删除"
        status=1
      fi
    else
      say "仓库中已没有 runner $runner_name（ephemeral runner 跑完任务会自行注销）"
    fi
  fi
  if [ -n "$work" ] && [ -d "$work" ]; then
    chmod -R u+w "$work" 2> /dev/null
    if rm -rf "$work"; then
      say "已删除临时目录 $work"
    else
      warn "没能完全删除临时目录 $work，请手动删除"
      status=1
    fi
  fi
  if [ "$status" -eq 0 ]; then
    say "完成。本机只留下 rustup 的工具链（$rustup_home）"
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

work="$(mktemp -d "${TMPDIR:-/tmp}/lightning-release.XXXXXXXX")"
work="$(cd "$work" && pwd -P)"
say "临时目录：$work"

# ---------------------------------------------------------------------------------------
# 下载并校验 actions/runner
# ---------------------------------------------------------------------------------------
say "查询 actions/runner 的最新版本"
gh api repos/actions/runner/releases/latest > "$work/runner-release.json"
read -r version url expected < <(python3 -I - "$work/runner-release.json" "$PLATFORM" <<'PY'
import json, re, sys
release = json.load(open(sys.argv[1], encoding="utf-8"))
platform = sys.argv[2]
version = release["tag_name"].lstrip("v")
suffix = "zip" if platform.startswith("win-") else "tar.gz"
name = f"actions-runner-{platform}-{version}.{suffix}"
urls = [a["browser_download_url"] for a in release.get("assets", []) if a.get("name") == name]
found = re.findall(
    r"<!--\s*BEGIN SHA " + re.escape(platform) + r"\s*-->\s*([0-9a-fA-F]{64})\s*<!--\s*END SHA " + re.escape(platform) + r"\s*-->",
    release.get("body") or "",
)
if len(urls) != 1 or len(set(found)) != 1:
    sys.exit(f"release {version}: asset {name} or its published SHA-256 not found exactly once")
print(version, urls[0], found[0].lower())
PY
)
[ -n "${expected:-}" ] || die "没能从 actions/runner 的发布说明里读到 $PLATFORM 的 SHA-256"
case "$url" in
  https://github.com/actions/runner/releases/download/*) ;;
  *) die "意外的下载地址：$url" ;;
esac

archive="$work/actions-runner-$PLATFORM-$version.tar.gz"
say "下载 actions/runner $version（$PLATFORM）"
curl --fail --silent --show-error --location --proto '=https' --retry 3 --output "$archive" "$url"
actual="$(shasum -a 256 "$archive" | awk '{print $1}')"
if [ "$actual" != "$expected" ]; then
  die "SHA-256 不一致，拒绝使用：
  发布说明：$expected
  下载文件：$actual"
fi
say "SHA-256 校验通过：$actual"

mkdir "$work/runner"
tar -xzf "$archive" -C "$work/runner"
rm -f "$archive" "$work/runner-release.json"

# ---------------------------------------------------------------------------------------
# 注册 runner
# ---------------------------------------------------------------------------------------
runner_name="lightning-release-mac-$(openssl rand -hex 4)"
say "向 $REPO 注册 ephemeral runner $runner_name（标签 $LABEL）"
token="$(gh api -X POST "repos/$REPO/actions/runners/registration-token" --jq .token)"
[ -n "$token" ] || die "没能获取 runner 注册令牌"

# 任务的 PATH 在注册时记录（.path）：rustup 的代理放在最前面。
export PATH="$rustup_bin:$PATH"
(
  cd "$work/runner"
  ./config.sh --unattended --ephemeral --disableupdate --no-default-labels \
    --url "https://github.com/$REPO" --token "$token" \
    --name "$runner_name" --labels "$LABEL" --work "$work/w"
)
unset token

# runner 启动时读取 .env 并传给每个任务：Cargo 的注册表和源码、npm 的缓存都放进临时目录。
mkdir -p "$work/cargo" "$work/npm-cache"
{
  echo "CARGO_HOME=$work/cargo"
  echo "RUSTUP_HOME=$rustup_home"
  echo "npm_config_cache=$work/npm-cache"
} >> "$work/runner/.env"
export CARGO_HOME="$work/cargo" RUSTUP_HOME="$rustup_home" npm_config_cache="$work/npm-cache"

variable_set=true
gh variable set "$VARIABLE" --repo "$REPO" --body "$LABEL" > /dev/null
say "已设置仓库变量 $VARIABLE=$LABEL"

# ---------------------------------------------------------------------------------------
# 运行：一个任务，然后退出
# ---------------------------------------------------------------------------------------
# 独立的进程组，清理时可以连同子进程一起停掉。
set -m
"$work/runner/run.sh" > "$work/runner.log" 2>&1 &
runner_pid=$!
set +m
# runner 的输出直接显示在这里。
tail -n +1 -f "$work/runner.log" &
tail_pid=$!

say "等待 runner 上线"
online=""
for _ in $(seq 1 60); do
  kill -0 "$runner_pid" 2> /dev/null || break
  online="$(gh api "repos/$REPO/actions/runners?per_page=100" --paginate \
    --jq ".runners[] | select(.name == \"$runner_name\") | .status" 2> /dev/null | head -n 1)"
  [ "$online" = online ] && break
  sleep 2
done
if [ "$online" != online ]; then
  die "runner 没有上线（输出见上）"
fi

say "runner 已上线。现在推送发布标签，例如：git push origin v<version>"
say "release.yml 的 macOS 构建会在这台 Mac 上运行；跑完一个任务后本脚本自动清理并退出。"
say "不发布了就按 Ctrl+C（已在跑的任务会失败，记得在 Actions 页面取消那次运行）。"
echo

runner_status=0
wait "$runner_pid" || runner_status=$?
runner_pid=""
sleep 1
kill "$tail_pid" 2> /dev/null || true
wait "$tail_pid" 2> /dev/null || true
tail_pid=""

if [ "$runner_status" -ne 0 ]; then
  die "runner 以状态 $runner_status 退出"
fi
say "runner 已完成任务并退出"
