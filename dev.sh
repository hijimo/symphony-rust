#!/bin/bash

PROJECT_ROOT="$(cd "$(dirname "$0")" && pwd)"

# 可选：本地覆盖配置。不要提交包含真实密钥的 .env.local。
if [ -f "$PROJECT_ROOT/.env.local" ]; then
    set -a
    # shellcheck disable=SC1091
    source "$PROJECT_ROOT/.env.local"
    set +a
elif [ -f "$PROJECT_ROOT/.env" ]; then
    set -a
    # shellcheck disable=SC1091
    source "$PROJECT_ROOT/.env"
    set +a
fi

# 环境变量（开发用，生产环境请使用 .env 文件或密钥管理服务）
export JWT_SECRET="${JWT_SECRET:-dev-secret-key-at-least-32-chars-long}"
export ENCRYPTION_KEY="${ENCRYPTION_KEY:-MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=}"
export DATABASE_URL="${DATABASE_URL:-$PROJECT_ROOT/data.db}"
export SERVER_HOST="${SERVER_HOST:-0.0.0.0}"
export SERVER_PORT="${SERVER_PORT:-3000}"
export ADMIN_INIT_PASSWORD="${ADMIN_INIT_PASSWORD:-admin123}"
export RUST_LOG="${RUST_LOG:-web_platform=debug,tower_http=debug}"
export SYMPHONY_BIN="${SYMPHONY_BIN:-$PROJECT_ROOT/target/debug/symphony-platform}"
export SYMPHONY_WORKSPACE_ROOT="${SYMPHONY_WORKSPACE_ROOT:-$HOME/symphony-workspaces}"

# LLM 配置（新建需求对话、准入检查、告警信号起草、AI 生成 Issue）。
# AI_BASE_URL 和 AI_API_KEY 都存在时才启用。
# OpenAI 兼容服务：AI_BASE_URL 以 /v1 结尾，AI_MODEL 写模型名。新建需求对话会调用工具，模型要支持 function calling。
#   AI_BASE_URL=https://<host>/v1
#   AI_API_KEY=<your-key>
#   AI_MODEL=<model-name>
# Azure OpenAI：AI_BASE_URL 写资源地址，AI_MODEL 写部署名；GPT-5 类部署加 AI_MODEL_FAMILY=gpt5。
# 旧的 AZURE_OPENAI_BASEURL / AZURE_OPENAI_API_KEY / AZURE_OPENAI_MODEL 仍然有效，新变量优先。
export AI_MAX_TOKENS="${AI_MAX_TOKENS:-4096}"
export AI_RATE_LIMIT_PER_MINUTE="${AI_RATE_LIMIT_PER_MINUTE:-10}"
export AI_GLOBAL_RATE_LIMIT_PER_MINUTE="${AI_GLOBAL_RATE_LIMIT_PER_MINUTE:-30}"
for name in AI_BASE_URL AI_API_KEY AI_MODEL AI_MODEL_FAMILY AZURE_OPENAI_BASEURL AZURE_OPENAI_API_KEY AZURE_OPENAI_MODEL; do
    if [ -n "${!name:-}" ]; then
        export "$name"
    fi
done
AI_EFFECTIVE_URL="${AI_BASE_URL:-${AZURE_OPENAI_BASEURL:-}}"
AI_EFFECTIVE_KEY="${AI_API_KEY:-${AZURE_OPENAI_API_KEY:-}}"
AI_EFFECTIVE_MODEL="${AI_MODEL:-${AZURE_OPENAI_MODEL:-gpt-5.5}}"

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

cleanup() {
    echo ""
    echo -e "${YELLOW}Stopping services...${NC}"
    if [ -n "$BACKEND_PID" ] && kill -0 "$BACKEND_PID" 2>/dev/null; then
        kill "$BACKEND_PID"
        wait "$BACKEND_PID" 2>/dev/null
        echo -e "${GREEN}Backend stopped${NC}"
    fi
    if [ -n "$FRONTEND_PID" ] && kill -0 "$FRONTEND_PID" 2>/dev/null; then
        kill "$FRONTEND_PID"
        wait "$FRONTEND_PID" 2>/dev/null
        echo -e "${GREEN}Frontend stopped${NC}"
    fi
    exit 0
}

trap cleanup SIGINT SIGTERM

echo -e "${GREEN}=== Symphony Dev Environment ===${NC}"
echo -e "Project: $PROJECT_ROOT"
if [ -n "$AI_EFFECTIVE_URL" ] && [ -n "$AI_EFFECTIVE_KEY" ]; then
    echo -e "AI:      enabled (${AI_EFFECTIVE_MODEL}, family=${AI_MODEL_FAMILY:-auto})"
else
    echo -e "AI:      disabled (set AI_BASE_URL and AI_API_KEY to enable)"
fi
echo ""

# 安装 Symphony worker 使用的 skills（symphony-commit/pull/push/land）
"$PROJECT_ROOT/deploy/scripts/install-codex-skills.sh" || echo -e "${YELLOW}Skills install failed${NC}"

# 编译后端和被后端拉起的 Symphony worker
echo -e "${YELLOW}Building backend and Symphony worker...${NC}"
cargo build -p web-platform -p symphony-platform 2>&1
if [ $? -ne 0 ]; then
    echo -e "${RED}Backend or Symphony worker build failed${NC}"
    exit 1
fi
echo -e "${GREEN}Backend and Symphony worker build OK${NC}"

# 启动后端
echo -e "${YELLOW}Starting backend on :${SERVER_PORT}...${NC}"
cargo run -p web-platform &
BACKEND_PID=$!
sleep 2

if ! kill -0 "$BACKEND_PID" 2>/dev/null; then
    echo -e "${RED}Backend failed to start${NC}"
    exit 1
fi
echo -e "${GREEN}Backend running (PID: $BACKEND_PID)${NC}"

# 启动前端
echo -e "${YELLOW}Starting frontend...${NC}"
cd "$PROJECT_ROOT/web-frontend"
npm run dev -- --host 0.0.0.0 --port 5177 &
FRONTEND_PID=$!
cd "$PROJECT_ROOT"
sleep 2

if ! kill -0 "$FRONTEND_PID" 2>/dev/null; then
    echo -e "${RED}Frontend failed to start${NC}"
    cleanup
    exit 1
fi
echo -e "${GREEN}Frontend running (PID: $FRONTEND_PID)${NC}"

echo ""
echo -e "${GREEN}=== Dev environment ready ===${NC}"
echo -e "  Backend:  http://localhost:${SERVER_PORT}"
echo -e "  Frontend: http://localhost:5177"
echo -e "  API Docs: http://localhost:${SERVER_PORT}/swagger-ui"
echo ""
echo -e "${YELLOW}Press Ctrl+C to stop all services${NC}"

wait
