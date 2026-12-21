# ビルドステージ: Rust のツールチェーンはここだけに置く
FROM rust:1.100.1-slim-trixie AS build

WORKDIR /app
COPY . .

# Cargo.lock のとおりに解決する (ロックと食い違うなら失敗させる)
RUN cargo build --release --locked

# 実行ステージ: glibc と CA 証明書だけの最小イメージ (ビルドイメージと同じ Debian 13)。
# 組み込みの問題スナップショットはバイナリに入っているので、他のファイルは要らない。
# reqwest (Discord 通知) は OS の証明書ストアを使うため、CA 証明書を含むイメージにする。
FROM gcr.io/distroless/cc-debian13:nonroot

COPY --from=build /app/target/release/backend /backend

CMD ["/backend"]
