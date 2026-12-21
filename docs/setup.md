# jlpt-app-backend セットアップガイド

## 前提条件

- Rust 1.91 以上（Edition 2024。`firestore` クレートの要件。本番イメージは 1.100.1）
- Google Cloud プロジェクト（Firestore有効化済み）
- Docker（デプロイ時）

## 環境変数

`.env.local` ファイルを作成：

| 変数名 | 必須 | 説明 | デフォルト |
|--------|------|------|-----------|
| `PROJECT_ID` | Yes | Google Cloud プロジェクトID | - |
| `JWT_SECRET` | Yes | JWT署名用シークレットキー。未設定または空だと起動に失敗する | - |
| `FRONTEND_URL` | No | CORS許可オリジン | `https://jlpt.howlrs.net` |
| `PORT` | No | サーバーポート | 8080 |
| `ADMIN_EMAILS` | No | 管理者メールアドレス（カンマ区切り） | - |
| `SCHEDULER_SECRET` | No | `X-Scheduler-Secret` ヘッダ用の共有秘密。16文字未満は無効 (ヘッダ認証は常に拒否) | - |
| `DISCORD_WEBHOOK_URL` | No | 品質監視レポートの通知先 (10秒でタイムアウト) | - |

> **出題する問題:** 環境変数では切り替えない (`QUESTION_DATASET` は廃止済み)。出題は組み込みスナップショット `data/questions.json.gz` で決まり、承認済み (`quality_status: approved`) の1データセットだけを `jlpt-app-scripts` の curation で作る。スナップショットのテストが、承認済み以外の行や複数データセットの混在を検出する。

> **注意:** サインアップは全てのユーザーに開放されています。`ADMIN_EMAILS` は管理者ロールの制御のみに使用されます。

## ローカル開発

```bash
# ビルド
cargo build

# 実行
cargo run
```

サーバーが `http://0.0.0.0:8080` で起動する。

## デプロイ（Google Cloud Run）

```bash
gcloud run deploy backend --source .
```

Dockerfileによるマルチステージビルドが実行される：
1. `rust:1.100.1-slim` ベースイメージでリリースビルド
2. コンパイル済みバイナリを実行

## ディレクトリ構成

```
src/
├── main.rs           # エントリポイント（ルーター設定、CORS、DB接続）
├── api/              # APIハンドラー
│   ├── initial.rs    # ヘルスチェック
│   ├── meta.rs       # レベル・カテゴリメタデータ
│   ├── question.rs   # 問題取得
│   ├── user.rs       # ユーザー認証
│   ├── evaluate.rs   # 問題評価
│   └── utils.rs      # レスポンスユーティリティ
├── models/           # データモデル
│   ├── question.rs   # Question / SubQuestion
│   ├── user.rs       # User
│   ├── claim.rs      # JWT Claims
│   ├── evaluate.rs   # Vote
│   └── meta.rs       # Level / Category
└── common/           # 共通モジュール
    └── database.rs   # Firestore CRUD ラッパー
```

## 備考

- パスワード関連関数（ハッシュ化・検証）は `Result` を返す設計に変更済み（パニックしない）

## Firestore インデックス

以下の複合インデックスが必要：

- コレクション `questions`: `level_id` (ASC) + `category_id` (ASC)
- コレクション `user_answers`: `user_id` (ASC) + `answered_at` (DESC) — 学習履歴取得用
- コレクション `user_answers`: `user_id` (ASC) + `is_correct` (ASC) + `answered_at` (DESC) — 間違い一覧取得用
