# jlpt-app-backend API仕様

## 認証方式

| 項目 | 内容 |
|------|------|
| トークン形式 | JWT (HS256) |
| 送受信方式 | httpOnly Cookie (`access_token`) |
| Cookie属性 | `HttpOnly; SameSite=Lax; Path=/api; Max-Age=86400`。`Secure` は `FRONTEND_URL` (未設定・不正なら `https://jlpt.howlrs.net`) が `https://` のときだけ付く |
| 有効期限 | 24時間 |
| Claims | `{ user_id, email, exp, role }` |
| パスワードハッシュ | Argon2id |
| 管理者権限 | `ADMIN_EMAILS` 環境変数でメール一致判定 |

認証が必要なエンドポイントは、Cookie → Authorization ヘッダー（Bearer）の順でトークンを検索する（デュアルサポート）。

## セキュリティ

| 機能 | 詳細 |
|------|------|
| レート制限 | signin/signup: 5バースト/IP, evaluate: 10バースト/IP (tower_governor + SmartIpKeyExtractor) |
| セキュリティヘッダー | X-Frame-Options: DENY, X-Content-Type-Options: nosniff, Strict-Transport-Security |
| 入力バリデーション | メール形式 (Firestoreのドキュメントidに使えない文字 `/` などは不可)、パスワード8〜128**文字**、vote enum型 (`good`/`bad` のみ)、回答は選択肢のキーのみ |
| レスポンス圧縮 | `Accept-Encoding` に応じて gzip / br で圧縮 |
| エラー本文 | 内部のエラー文は返さない。詳細はログに残し、固定の日本語メッセージを返す |
| 外部呼び出しの制限 | Firestore は1呼び出し10秒 (問合せの応答が止まった場合も)、Discord通知は10秒でタイムアウト |
| ユーザー列挙防止 | 統一エラーメッセージ + ダミーArgon2比較（タイミング均一化） |
| CORS | 単一オリジン (FRONTEND_URL) + allow_credentials(true) |

## エンドポイント一覧

### パブリックAPI（認証不要）

#### `GET /api/public/health`

ヘルスチェック。

**レスポンス:** `200 OK`
```json
{
  "message": "success",
  "data": { "health": "ok" }
}
```

---

#### `GET /api/meta`

出題中のレベル・カテゴリと、カテゴリごとの問題数 (`reten`) を取得。
出題スナップショット (`data/questions.json.gz`) から組み立てるため、データベースは読まない。
問題が1件もないカテゴリは含まれない。

**レスポンス:** `200 OK`
```json
{
  "message": "success",
  "data": {
    "levels": [{ "id": 1, "name": "N1" }],
    "categories": [{ "level_id": 1, "id": 1, "name": "語彙", "reten": 50 }]
  }
}
```

---

#### `GET /api/level/{level_id}/categories/{category_id}/questions`

指定レベル・カテゴリの問題を取得。出題スナップショットから返す（データベースは読まない）。

**パスパラメータ:**

| パラメータ | 型 | 説明 |
|-----------|-----|------|
| `level_id` | u32 | JLPTレベル (1-5) |
| `category_id` | u32 | カテゴリID |

**クエリパラメータ:**

| パラメータ | 型 | 必須 | 説明 |
|-----------|-----|------|------|
| `limit` | u32 | No | 取得件数。**省略時は10、上限は50** (50より大きい値は50になる)。順序は常にランダムで、1回の応答に同じ問題は重複しない |

**レスポンス:** `200 OK`。`data` は問題の配列 (形は下の「公開される問題の形」)。

**エラー:** `404 Not Found`

---

#### `GET /api/level/{level_id}/questions`

指定レベルの全カテゴリから問題をランダム取得。カテゴリ横断クイズ用。
カテゴリをランダムな順に1問ずつ巡回して選ぶため、問題数の多いカテゴリに偏らない。

**パスパラメータ:**

| パラメータ | 型 | 説明 |
|-----------|-----|------|
| `level_id` | u32 | JLPTレベル (1-5) |

**クエリパラメータ:**

| パラメータ | 型 | 必須 | 説明 |
|-----------|-----|------|------|
| `limit` | u32 | No | 取得件数。**省略時は10、上限は50** (50より大きい値は50になる)。カテゴリを巡回して選ぶ |

**レスポンス:** `200 OK`。`data` は問題の配列 (形は下の「公開される問題の形」)。

**エラー:** `404 Not Found`

---

#### `GET /api/questions/{id}`

問題を1件取得。出題スナップショットにあればそれを返し、なければ Firestore を読む
（解答履歴に残っている、現在は出題していない問題のため）。

**レスポンス:** `200 OK` / `404 Not Found` / `500 Internal Server Error`

**公開される問題の形:** 問題の取得 (上の3つ) は次のフィールドだけを返す。管理用のメタデータ
(`generated_by`, `dataset`, `quality_status`) は含めない。管理者API (`/api/admin/...`) の `question` には含まれる。

```json
{
  "id": "...", "level_id": 5, "level_name": "n5",
  "category_id": "2", "category_name": "漢字読み",
  "sentence": "...", "prerequisites": null,
  "sub_questions": [
    { "id": 1, "sentence": "...", "prerequisites": null,
      "select_answer": [{ "key": "1", "value": "..." }], "answer": "2" }
  ],
  "audio": "https://storage.googleapis.com/jlpt-howlrs-audio/audio/v1/<id>-<hash>.mp3"
}
```

`audio` は聴解（課題理解・ポイント理解・概要理解）と発話（発話表現・即時応答）の問題にだけ付く、
会話・場面説明・質問を読み上げた MP3。jlpt-app-scripts の `tools/tts_generate.py` が文面から一度だけ作り、
スナップショットに載せる。文面が変わって音声が古くなった問題には付かない（キーごと省く）。

---

#### `GET /api/evaluate/{vote}`

問題に対する評価を記録。レート制限あり（10バースト/IP）。

**パスパラメータ:**

| パラメータ | 型 | 説明 |
|-----------|-----|------|
| `vote` | enum | `good` または `bad`（それ以外は400エラー） |

**クエリパラメータ:**

| パラメータ | 型 | 必須 | 説明 |
|-----------|-----|------|------|
| `parent_id` | String | Yes | 問題のID（最大128文字）。出題中の問題のほか、履歴から開ける出題外の問題も受け付ける |
| `child_id` | String | Yes | その問題の小問ID (`sub_questions[].id`、数値) |

**レスポンス:** `200 OK` / `400 Bad Request`（IDが長すぎる、存在しない問題、小問IDがその問題の小問でない） / `503 Service Unavailable`（問題の照会に失敗） / `500 Internal Server Error`

---

#### `POST /api/signup`

ユーザー登録。レート制限あり（5バースト/IP）。

**リクエストボディ:**
```json
{
  "email": "user@example.com",
  "password": "password123"
}
```

**バリデーション:**
- メール: 形式チェック（@, ドット, 最大254文字）。メールはユーザーのドキュメントidになるため、`/` を含むなどidにできない文字列も不可
- パスワード: 8〜128文字 (バイト数ではなく文字数)

**レスポンス:** `200 OK`

**エラー:** `400 Bad Request`（バリデーション失敗） / `409 Conflict`（そのメールアドレスは登録済み。`error`: 「このメールアドレスは登録済みです」） / `500 Internal Server Error`

---

### 認証API（認証不要 / Cookie設定）

#### `POST /api/signin`

ユーザーログイン。成功時に httpOnly Cookie を設定。レート制限あり（5バースト/IP）。

**リクエストボディ:**
```json
{
  "email": "user@example.com",
  "password": "password123"
}
```

**成功レスポンス:** `200 OK` + `Set-Cookie: access_token=<JWT>`
```json
{
  "message": "success",
  "data": {
    "user_id": "019ceb10-...",
    "email": "user@example.com",
    "role": "admin"
  }
}
```

`role` は管理者の場合のみ `"admin"`、一般ユーザーは `null`。

**エラー:** `401 Unauthorized`（統一メッセージ: 「メールアドレスまたはパスワードが正しくありません」。ユーザーがいない場合も同じ） / `503 Service Unavailable`（ユーザー情報の読み取りに失敗。「認証処理に失敗しました」） / `500 Internal Server Error`

---

#### `GET /api/auth/me`

Cookie内のJWTを検証し、認証状態を返す。

**認証:** Cookie (access_token)

**レスポンス:** `200 OK`
```json
{
  "message": "success",
  "data": {
    "user_id": "019ceb10-...",
    "email": "user@example.com",
    "role": "admin"
  }
}
```

**エラー:** `401 Unauthorized`

---

#### `GET /api/private/health`

ヘルスチェック (`/api/public/health` と同じ形)。

---

#### `POST /api/auth/logout`

Cookieをクリアしてログアウト。

**レスポンス:** `200 OK` + `Set-Cookie: access_token=; Max-Age=0`

---

### ユーザーAPI（Cookie認証必須）

#### `POST /api/answers`

ユーザーの回答を記録。不正解の場合は `user_answers` に保存（同一問題は上書き）、`user_stats` を更新。

**リクエストボディ:**
```json
{
  "question_id": "uuid",
  "sub_question_id": 1,
  "selected_answer": "2"
}
```

`selected_answer` はその小問の選択肢の `key` のどれか。

**レスポンス:** `200 OK`
```json
{
  "message": "success",
  "data": { "is_correct": false }
}
```

**エラー:** `400 Bad Request`（`selected_answer` が選択肢のキーでない） / `404 Not Found`（問題・小問がない） / `500 Internal Server Error`

統計 (`user_stats`) を読めなかったときは、統計を書かずに (既存の累計を空の文書で上書きしないため) 誤答の記録だけ残し、`200` で採点結果を返す。

---

#### `GET /api/users/me/history?limit=50`

不正解の回答履歴を取得。`question_id` で重複除外し、最新のみ返却。

**クエリパラメータ:**

| パラメータ | 型 | 必須 | 説明 |
|-----------|-----|------|------|
| `limit` | u32 | No | 取得件数上限（デフォルト: 50、最大: 200） |

`limit` は重複を除いた後の件数に掛かる (同じ問題の小問が複数あっても1件)。出題中にも Firestore にもない問題の記録は
削除されるが、問題の確認に失敗したときは何も削除せず、その問題を一覧に出さない。

---

#### `GET /api/users/me/stats`

カテゴリ別正答率統計を取得。

**レスポンス:** `200 OK`
```json
{
  "message": "success",
  "data": {
    "total_answers": 100,
    "total_correct": 75,
    "overall_accuracy": 75.0,
    "levels": [
      {
        "level_name": "N3",
        "total": 50,
        "correct": 40,
        "accuracy": 80.0,
        "categories": [
          { "category_name": "文法", "total": 20, "correct": 15, "accuracy": 75.0 }
        ]
      }
    ]
  }
}
```

---

#### `GET /api/users/me/mistakes?limit=20`

不正解回答の詳細一覧を取得。`limit` の最大は200。

---

#### `POST /api/questions/{id}/report`

問題を報告する（Cookie認証必須）。同じユーザーの同じ問題への二重報告は `409 Conflict`（「既に報告済みです」）。

**レスポンス:** `200 OK`（`{ "reported": true }`） / `404 Not Found`（問題がない） / `409 Conflict` / `500 Internal Server Error`

---

### 管理者API（Cookie認証 + 管理者権限必須）

#### `GET /api/admin/votes/summary`
投票サマリー。

#### `GET /api/admin/questions/bad`
低品質問題一覧 (bad が good 以上の問題)。各行は `question`・`good_count`・`bad_count`・`bad_rate` と、
いま出題しているかを表す `served`。問題が削除済みのときは `question` が `{ "id", "error" }` になる。

#### `GET /api/admin/stats`
レベル別統計。問題数は出題中のスナップショットから数える。投票数には、出題をやめた問題への投票も含む。

#### `GET /api/admin/coverage-stats`
カバレッジ分析データ。出題中のスナップショットから数える (データベースは読まない)。

#### `GET /api/admin/questions/{id}`
問題詳細。

#### `DELETE /api/admin/questions/{id}`
問題削除。Firestore の文書を消し、その問題への `user_answers` もリクエストの中で連鎖削除する。

**レスポンス:** `200 OK`: `{ "deleted": "<id>", "user_answers_cleaned": 3, "user_answers_failed": 0 }`

**エラー:** `409 Conflict`（出題中の問題。出題は組み込みスナップショットから行うため、Firestore から消しても出題され続ける。出題から外すには `jlpt-app-scripts` の curation で review patch `exclude: true` を作り、`publish_snapshot.sh` でスナップショットを作り直してデプロイする。連鎖削除もしない） / `500 Internal Server Error`（削除に失敗。連鎖削除もしない）

#### `POST /api/admin/questions/bulk-delete`
問題一括削除。

**リクエストボディ:**
```json
{ "ids": ["uuid1", "uuid2"] }
```

重複したidは1件として数える。最大500件。1回に16件ずつ並行して削除する。

**レスポンス:** `200 OK`: `{ "deleted": 2, "failed": 0, "user_answers_cleaned": 3, "user_answers_failed": 0 }`。
`user_answers` の連鎖削除は、削除できた問題の分だけ行う。

**エラー:** `400 Bad Request`（501件以上） / `409 Conflict`（出題中の問題が1件でも含まれる。何も削除しない） / `500 Internal Server Error`

#### `GET /api/admin/reports`
問題ごとの報告件数 (`[{ "question_id", "report_count" }]`、件数の降順)。件数の上限なしで全件を数える。

#### `GET /api/admin/duplicates`
Firestore の問題について、重複グループ数・削除できる小問数・スキップ数を返す。

#### `POST /api/admin/monitor-quality`
問題品質監視（Admin JWT または X-Scheduler-Secret ヘッダで認証。`SCHEDULER_SECRET` は16文字以上、定数時間で比較）。
クエリ `execute=true` で削除する。削除対象は、選択肢と正解が同じ**かつ問題文 (NFKC正規化) も同じ**もの
(`duplicates_exact`) と品質異常の問題。選択肢と正解だけが同じで問題文が違うものは警告 (`duplicates_key_only`、削除しない)。
削除は16件ずつ並行して行う。

**エラー:** `401 Unauthorized`（認証失敗） / `400 Bad Request`（`level` が不正）

---

## エラーの形

- ハンドラが返すエラー: `{ "message": "error", "error": "<日本語の固定メッセージ>" }`。成功は `{ "message": "...", "data": ... }`。
- 認証エラー (`401` / `403`): `{ "code": <status>, "error": "<Invalid token | Forbidden>" }`。
  管理者APIを一般ユーザーが呼ぶと `403 Forbidden`。

---

## CORS設定

| 項目 | 値 |
|------|-----|
| 許可オリジン | `FRONTEND_URL` 環境変数 |
| 許可メソッド | GET, POST, PUT, DELETE, OPTIONS |
| 許可ヘッダー | Content-Type, Authorization |
| Credentials | 有効 |
