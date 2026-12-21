#!/bin/bash
set -euo pipefail

# JLPT Backend - Cloud Run デプロイスクリプト
# Usage: JLPT_GCLOUD_ACCOUNT=<このプロジェクトを操作できるアカウント> ./deploy.sh
#
# gcloud の構成 (configurations) は切り替えない。プロジェクトとアカウントを各コマンドに
# 明示するので、どの構成が有効でも同じ場所にデプロイされ、端末の設定も変わらない。

PROJECT_ID="argon-depth-446413-t0"
SERVICE_NAME="backend"
REGION="asia-northeast1"
ACCOUNT="${JLPT_GCLOUD_ACCOUNT:?JLPT_GCLOUD_ACCOUNT に ${PROJECT_ID} を操作できるアカウントを指定してください}"
GCLOUD=(gcloud --project="${PROJECT_ID}" --account="${ACCOUNT}")

echo "=== JLPT Backend Deploy ==="
echo "Project: ${PROJECT_ID}"
echo "Service: ${SERVICE_NAME}"
echo "Region:  ${REGION}"
echo ""

# --- Pre-deploy checks ---

# 1. 指定のアカウントで対象サービスが見えること (アカウント・プロジェクトの取り違え防止)
echo "--- Pre-deploy: デプロイ先の確認 ---"
SERVICE_URL=$("${GCLOUD[@]}" run services describe "${SERVICE_NAME}" --region="${REGION}" --format="value(status.url)")
echo "  現在のサービス: ${SERVICE_URL}"

# デプロイ前に、トラフィックを受けているリビジョンを控える (戻す先)
PREV_REVISION=$("${GCLOUD[@]}" run services describe "${SERVICE_NAME}" --region="${REGION}" --format="value(status.traffic[0].revisionName)")
if [ -z "${PREV_REVISION}" ]; then
    echo "ERROR: 現在のリビジョンを取得できません。戻し先が分からないのでデプロイを中止します"
    exit 1
fi
echo "  現在のリビジョン (戻し先): ${PREV_REVISION}"

# 2. テスト (組み込む問題スナップショット data/questions.json.gz の整合性を含む)
echo "--- Pre-deploy: cargo test ---"
cargo test
echo ""

# --- Deploy ---
echo "--- Cloud Run にデプロイ中... ---"
"${GCLOUD[@]}" run deploy "${SERVICE_NAME}" \
    --source . \
    --region="${REGION}" \
    --allow-unauthenticated

# --- Post-deploy verification ---
echo ""
echo "--- Post-deploy: /api/meta ---"
sleep 5
META=$(curl -s --max-time 20 "${SERVICE_URL}/api/meta" || true)
TOTAL=$(printf '%s' "${META}" | python3 -c 'import json,sys; print(sum(c.get("reten") or 0 for c in json.load(sys.stdin)["data"]["categories"]))' 2>/dev/null || echo 0)
if [ "${TOTAL}" -gt 0 ]; then
    echo "  OK: ${TOTAL}問を配信中"
else
    echo "ERROR: ${SERVICE_URL}/api/meta から問題数を取得できません"
    echo "  直前のリビジョンに戻す場合:"
    echo "    gcloud --project=${PROJECT_ID} --account=${ACCOUNT} run services update-traffic ${SERVICE_NAME} --region=${REGION} --to-revisions=${PREV_REVISION}=100"
    exit 1
fi

echo ""
echo "=== デプロイ完了: ${SERVICE_URL} ==="
echo "戻す場合: gcloud --project=${PROJECT_ID} --account=${ACCOUNT} run services update-traffic ${SERVICE_NAME} --region=${REGION} --to-revisions=${PREV_REVISION}=100"
