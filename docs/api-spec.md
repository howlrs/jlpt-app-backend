# jlpt-app-backend API仕様

## 認証方式

| 項目 | 内容 |
|------|------|
| トークン形式 | JWT (HS256) |
| 送受信方式 | httpOnly Cookie (`access_token`) |
| Cookie属性 | `HttpOnly; Secure; SameSite=Lax; Path=/api; Max-Age=86400` |
| 有効期限 | 24時間 |
| Claims | `{ user_id, email, exp, role, ad_free }`（`ad_free` は広告非表示の購入状況。これより前に発行したトークンでは `false` として読む） |
| パスワードハッシュ | Argon2id |
| 管理者権限 | `ADMIN_EMAILS` 環境変数でメール一致判定 |

認証が必要なエンドポイントは、Cookie → Authorization ヘッダー（Bearer）の順でトークンを検索する（デュアルサポート）。

## セキュリティ

| 機能 | 詳細 |
|------|------|
| レート制限 | signin/signup: 5バースト/IP, billing (checkout/confirm/status): 5バースト/IP, evaluate: 10バースト/IP (tower_governor + SmartIpKeyExtractor) |
| セキュリティヘッダー | X-Frame-Options: DENY, X-Content-Type-Options: nosniff, Strict-Transport-Security |
| 入力バリデーション | メール形式、パスワード8〜128文字、vote enum型 (`good`/`bad` のみ) |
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
| `limit` | u32 | No | 取得件数上限。順序は常にランダムで、1回の応答に同じ問題は重複しない |

**レスポンス:** `200 OK`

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
| `limit` | u32 | No | 取得件数上限（指定時はランダム順） |

**レスポンス:** `200 OK`

**エラー:** `404 Not Found`

---

#### `GET /api/questions/{id}`

問題を1件取得。出題スナップショットにあればそれを返し、なければ Firestore を読む
（解答履歴に残っている、現在は出題していない問題のため）。

**レスポンス:** `200 OK` / `404 Not Found`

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
| `parent_id` | String | No | 問題ID（最大128文字） |
| `child_id` | String | No | 小問ID（最大128文字） |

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
- メール: 形式チェック（@, ドット, 最大254文字）
- パスワード: 8〜128文字

**レスポンス:** `200 OK`

**エラー:** `400 Bad Request`（バリデーション失敗） / `500 Internal Server Error`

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
    "role": "admin",
    "ad_free": false
  }
}
```

`role` は管理者の場合のみ `"admin"`、一般ユーザーは `null`。
`ad_free` はサインイン時に `entitlements/{user_id}` を読んで決める（読めなくてもサインインは成功させ、`false` とする）。

**エラー:** `401 Unauthorized`（統一メッセージ: 「メールアドレスまたはパスワードが正しくありません」）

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
    "role": "admin",
    "ad_free": false
  }
}
```

`ad_free` はトークン発行時の値（データベースは読まない）。別の端末で購入した直後は古いことがあり、`GET /api/billing/status` で更新できる。

**エラー:** `401 Unauthorized`

---

#### `POST /api/auth/logout`

Cookieをクリアしてログアウト。

**レスポンス:** `200 OK` + `Set-Cookie: access_token=; Max-Age=0`

---

### 広告非表示の購入API（Stripe Checkout）

買い切りの「広告非表示」を Stripe Checkout で販売する。購入は `entitlements/{user_id}` に記録する。
`STRIPE_API_KEY`・`STRIPE_WEBHOOK_SECRET`・`STRIPE_PRICE_ID` のどれかが未設定なら、
offer は `available: false`、それ以外は `503` を返す（購入を受け付けない）。

流れ: `POST /api/billing/checkout` → Stripe の決済画面 → `{FRONTEND_URL}/ad-free/success?session_id=...` に戻る →
`POST /api/billing/confirm` で記録してトークンを更新。画面を閉じられても Webhook が同じ記録をする（どちらも何度呼ばれても結果は同じ）。

#### `GET /api/billing/offer`

購入できるかと価格。認証不要。価格は `STRIPE_PRICE_ID` の Price から取得してメモリに保持する（Price の金額は作成後に変えられないため）。

**レスポンス:** `200 OK`
```json
{ "message": "success", "data": { "available": true, "amount": 480, "currency": "jpy" } }
```
`amount` は最小通貨単位（JPY なら円）。Price が無効・買い切りでない・取得できないときは `{ "available": false }`。

---

#### `POST /api/billing/checkout`

Stripe Checkout Session（`mode=payment`）を作り、決済画面の URL を返す。Cookie認証必須・レート制限あり。
`client_reference_id` に user_id、`customer_email` にログイン中のメールアドレス、`metadata.purpose` に `jlpt_ad_free` を入れる。
同じ利用者の10分以内の要求には同じ Checkout Session を返す（`Idempotency-Key` を利用者と10分の区切りから作る）。2つのタブで押しても二重に払えない。

**レスポンス:** `200 OK` `{ "data": { "url": "https://checkout.stripe.com/..." } }`

**エラー:** `401`（未ログイン）、`409`（購入済み）、`502`（Stripe API エラー）、`503`（未設定）

---

#### `POST /api/billing/confirm`

決済画面から戻った直後に呼ぶ。Checkout Session を Stripe から取得し、ログイン中の利用者の支払い済みの購入なら記録して、
`ad_free: true` のトークンを Cookie に入れ直す。Cookie認証必須・レート制限あり。

**リクエストボディ:** `{ "session_id": "cs_..." }`

**レスポンス:** `200 OK`
- `{ "data": { "ad_free": true } }` + `Set-Cookie`（記録済み）
- `{ "data": { "ad_free": false, "pending": true } }`（コンビニ払いなどで未入金。入金されると Webhook が記録する）

**エラー:** `400`（ID の形式が違う）、`401`、`403`（別の利用者の購入、このアプリの購入でない、または取り消し済みの購入）、`502`、`503`

---

#### `GET /api/billing/status`

データベース上の購入状況を返す。トークンの `ad_free` と違えば、正しい値のトークンを Cookie に入れ直す。Cookie認証必須・レート制限あり。

**レスポンス:** `200 OK` `{ "data": { "ad_free": true } }`

---

#### `POST /api/billing/webhook`

Stripe からのイベント。`Stripe-Signature` を `STRIPE_WEBHOOK_SECRET` で検証し（HMAC-SHA256、5分以上前の署名は拒否）、
`checkout.session.completed` と `checkout.session.async_payment_succeeded` のうち、`metadata.purpose = jlpt_ad_free` で
支払い済みのものだけを記録する。ほかのイベント・ほかの商品の決済は `200` で受け流す（`checkout.session.async_payment_failed` も、何も付与していないので受け流す）。認証・レート制限なし。
API リクエストは `Stripe-Version: 2026-11-18.endive` に固定している。Webhook エンドポイントも同じバージョンで作る。

**エラー:** `400`（署名なし・不一致・期限切れ・解釈できない本文）、`500`（記録に失敗。Stripe が再送する）、`503`（未設定）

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

**レスポンス:** `200 OK`
```json
{
  "message": "success",
  "data": { "is_correct": false }
}
```

---

#### `GET /api/users/me/history?limit=50`

不正解の回答履歴を取得。`question_id` で重複除外し、最新のみ返却。

**クエリパラメータ:**

| パラメータ | 型 | 必須 | 説明 |
|-----------|-----|------|------|
| `limit` | u32 | No | 取得件数上限（デフォルト: 50） |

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

不正解回答の詳細一覧を取得。

---

### 管理者API（Cookie認証 + 管理者権限必須）

#### `GET /api/admin/votes/summary`
投票サマリー。

#### `GET /api/admin/questions/bad`
低品質問題一覧。

#### `GET /api/admin/stats`
レベル別統計。

#### `GET /api/admin/coverage-stats`
カバレッジ分析データ。

#### `GET /api/admin/questions/{id}`
問題詳細。

#### `DELETE /api/admin/questions/{id}`
問題削除。

#### `POST /api/admin/questions/bulk-delete`
問題一括削除。

**リクエストボディ:**
```json
{ "ids": ["uuid1", "uuid2"] }
```

#### `POST /api/admin/monitor-quality`
問題品質監視（Admin JWT または X-Scheduler-Secret ヘッダで認証）。

---

## CORS設定

| 項目 | 値 |
|------|-----|
| 許可オリジン | `FRONTEND_URL` 環境変数 |
| 許可メソッド | GET, POST, PUT, DELETE, OPTIONS |
| 許可ヘッダー | Content-Type, Authorization |
| Credentials | 有効 |
