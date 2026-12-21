#!/usr/bin/env bash
# GhostHand 2.0 统一构建与测试验收脚本（Linux/macOS）。
#
# 与 scripts/verify-all.ps1 行为一致：按 go.work 的四个 module 分别测试，再执行
# Rust workspace 测试编译与 Windows Helper 构建（dotnet 可用时）。默认连续三轮，
# 每轮日志保留在 artifacts/verify/<时间戳>/，任一失败即以非零退出码结束。
#
# 用法：
#   ./scripts/verify-all.sh                # 连续三轮完整验收
#   ROUNDS=1 SKIP="dotnet" ./scripts/verify-all.sh
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROUNDS="${ROUNDS:-3}"
SKIP="${SKIP:-}"
STAMP="$(date +%Y%m%d-%H%M%S)"
LOG_DIR="$REPO_ROOT/artifacts/verify/$STAMP"
mkdir -p "$LOG_DIR"

GO_MODULES=(backend frontend/core frontend/launcher proto)
HELPER_PROJECT="$REPO_ROOT/frontend/helper-windows/GhostHand.Helper/GhostHand.Helper.csproj"
SUMMARY="$LOG_DIR/summary.txt"
FAILED=0

skip() {
    case " $SKIP " in
        *" $1 "*) return 0 ;;
        *) return 1 ;;
    esac
}

run_step() {
    local name="$1"; shift
    local workdir="$1"; shift
    local log="$LOG_DIR/$name.log"
    printf '\n==> %s\n    cwd: %s\n    cmd: %s\n' "$name" "$workdir" "$*"
    local start end status
    start=$(date +%s)
    ( cd "$workdir" && "$@" ) >"$log" 2>&1
    status=$?
    end=$(date +%s)
    cat "$log"
    if [ "$status" -ne 0 ]; then
        printf '    FAILED (exit %d) — see %s\n' "$status" "$log" >&2
        FAILED=$((FAILED + 1))
        printf 'FAIL  %-46s exit=%d %ss  %s\n' "$name" "$status" "$((end - start))" "$log" >>"$SUMMARY"
    else
        printf '    ok (%ss)\n' "$((end - start))"
        printf 'PASS  %-46s exit=0 %ss  %s\n' "$name" "$((end - start))" "$log" >>"$SUMMARY"
    fi
    return 0
}

: >"$SUMMARY"
printf 'GhostHand verify-all summary\ngenerated: %s\nrounds: %s\nlogs: %s\n\n' \
    "$(date -Iseconds)" "$ROUNDS" "$LOG_DIR" >>"$SUMMARY"

for ((round = 1; round <= ROUNDS; round++)); do
    printf '\n########## round %d / %d ##########\n' "$round" "$ROUNDS"

    if ! skip go; then
        for module in "${GO_MODULES[@]}"; do
            if [ ! -f "$REPO_ROOT/$module/go.mod" ]; then
                echo "skip $module (go.mod not found)" >&2
                continue
            fi
            run_step "go-test-${module//\//_}-round$round" "$REPO_ROOT/$module" go test ./...
        done
    fi

    if ! skip rust; then
        run_step "cargo-test-no-run-round$round" "$REPO_ROOT" cargo test --workspace --no-run
    fi

    if ! skip dotnet; then
        if command -v dotnet >/dev/null 2>&1; then
            run_step "dotnet-build-helper-round$round" "$REPO_ROOT" \
                dotnet build "$HELPER_PROJECT" --no-restore
        else
            echo "skip dotnet (not installed)" >&2
        fi
    fi
done

if [ "$FAILED" -eq 0 ]; then
    echo "RESULT: ALL CHECKS PASSED" | tee -a "$SUMMARY"
    exit 0
fi
echo "RESULT: $FAILED CHECK(S) FAILED" | tee -a "$SUMMARY"
exit 1
