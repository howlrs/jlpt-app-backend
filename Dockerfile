# ビルドステージ
FROM rust:1.100.1-slim

# 作業ディレクトリを作成
WORKDIR /app
COPY . .

RUN cargo build --release

CMD [ "./target/release/backend" ]