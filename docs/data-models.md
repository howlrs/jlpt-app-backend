# jlpt-app-backend データモデル

## Firestore コレクション

### `questions` コレクション

JLPT問題データ。

```rust
struct Question {
    id: String,                    // ドキュメントID（UUID）
    level_id: u32,                 // JLPTレベル (1=N1, 2=N2, ..., 5=N5)
    level_name: String,            // レベル表示名 ("N1"〜"N5")
    category_id: Option<u32>,      // カテゴリID
    category_name: String,         // カテゴリ名 ("文法", "語彙" 等)
    sentence: String,              // 問題文（大問）
    prerequisites: Option<String>, // 前提条件・文脈
    generated_by: Option<String>,  // 生成に使用したGeminiモデル名
    sub_questions: Vec<SubQuestion>, // 小問リスト
}

struct SelectAnswer {
    key: String,                   // 選択肢番号 ("1"〜"4")
    value: String,                 // 選択肢テキスト
}

struct SubQuestion {
    id: u32,                       // 小問ID（連番）
    sentence: Option<String>,      // 小問文
    prerequisites: Option<String>, // 前提条件
    select_answer: Vec<SelectAnswer>, // 選択肢（4択）
    answer: String,                // 正解 ("1"〜"4")
}
```

**備考:**
- `category_id` はString/Numberの混在に対応するカスタムデシリアライザを実装（パース失敗時はNone）
- Firestoreの複合インデックスで `level_id` + `category_id` の絞り込みに対応
- 投票データは `votes` コレクションで別途管理

---

### `levels` コレクション

JLPTレベルマスタ。

```rust
struct Value {
    id: u32,       // レベルID (1-5)
    name: String,  // 表示名 ("N1"〜"N5")
}
```

---

### `categories` コレクション

カテゴリマスタ。

```rust
struct CatValue {
    level_id: u32,        // 所属レベルID
    id: u32,              // カテゴリID
    name: String,         // カテゴリ名
    reten: Option<u32>,   // 問題数
}
```

---

### `users` コレクション

ユーザーデータ。ドキュメントキーはメールアドレス。

```rust
struct User {
    id: String,                       // ドキュメントID
    user_id: String,                  // ユーザーID（UUID v7）
    email: String,                    // メールアドレス（キー）
    password: String,                 // パスワード（Argon2ハッシュ）
    ip: Option<String>,               // IPアドレス
    language: Option<String>,         // 言語設定
    country: Option<String>,          // 国情報
    created_at: Option<DateTime<Utc>>, // 作成日時
}
```

---

### `entitlements` コレクション

購入した権利。ドキュメントキーは user_id（JWT の `user_id` と同じ値）。いまは広告非表示（買い切り）だけ。
`POST /api/billing/confirm` と Stripe Webhook が書き、サインインと `/api/billing/*` が読む。

```rust
struct Entitlement {
    user_id: String,
    ad_free: bool,                       // 返金などで取り消すときは false にする（checkout_session_id は残す）
    source: String,                      // "stripe"
    checkout_session_id: Option<String>, // cs_...
    payment_intent_id: Option<String>,   // pi_...
    amount_total: Option<i64>,           // 最小通貨単位（JPY なら円）
    currency: Option<String>,            // "jpy"
    granted_at: DateTime<Utc>,
}
```

Checkout Session は返金後も `paid` のままなので、`ad_free=false` で同じ `checkout_session_id` の記録があれば、その購入では付与し直さない
（confirm は 403、Webhook は受け流す）。別の新しい購入なら上書きする。
取り消しはその利用者の次のサインイン（最長24時間後）から反映される。ただし端末に記憶した広告非表示（frontend の `jlpt:ad-free`）は、
その端末で別のアカウントにサインインするかログアウトするまで残る。

---

### `votes` コレクション

問題評価データ。

```rust
struct Vote {
    id: String,                 // UUID v4
    vote: String,               // "good" または "bad"
    where_to: Option<String>,   // コレクション種別 ("questions")
    parent_id: String,          // 問題ID
    child_id: String,           // 小問ID
    created_at: i64,            // Unixタイムスタンプ
}
```

### `user_answers` コレクション

ユーザーの回答履歴データ。

```rust
struct UserAnswer {
    user_id: String,            // ユーザーID
    question_id: String,        // 問題ID
    sub_question_id: u32,       // 小問ID
    level_id: u32,              // JLPTレベル
    category_name: String,      // カテゴリ名
    selected_answer: String,    // ユーザーの選択した回答
    correct_answer: String,     // 正解
    is_correct: bool,           // 正解かどうか
    answered_at: i64,           // 回答日時（Unixタイムスタンプ）
}
```

**備考:**
- ドキュメントIDは自動生成（auto_id）
- `user_id` + `answered_at` でユーザー別の回答履歴をソート取得
- `is_correct` フィールドで不正解のみの絞り込みが可能

---

## ER図（概念）

```
levels 1───* categories
               │
questions ─────┘  (level_id + category_id で関連)
    │
    └── sub_questions (埋め込み配列)

users (独立)
  │
  └── user_answers (user_id で参照)

votes ───── questions (parent_id で参照)
```
