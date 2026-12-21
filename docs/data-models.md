# jlpt-app-backend データモデル

## Firestore コレクション

### `questions` コレクション

JLPT問題データ。

```rust
struct Question {
    id: String,                    // ドキュメントID（UUID）
    level_id: u32,                 // JLPTレベル (1=N1, 2=N2, ..., 5=N5)
    level_name: String,            // レベル表示名 ("N1"〜"N5")
    category_id: Option<String>,   // カテゴリID ("2" など。数値で保存された行も文字列にする)
    category_name: String,         // カテゴリ名 ("文法", "語彙" 等)
    sentence: String,              // 問題文（大問）
    prerequisites: Option<String>, // 前提条件・文脈
    generated_by: Option<String>,  // 生成に使用したAIモデル名 (管理者API のみ返す)
    dataset: Option<String>,       // 出題データセット名 (管理者API のみ返す)
    quality_status: Option<String>, // 品質状態。出題中は全行 "approved" (管理者API のみ返す)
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
- 出題は Firestore ではなく組み込みスナップショット (`data/questions.json.gz`) から行う。`level_name` はスナップショットでは小文字 (`n1`〜`n5`)。
  承認済み (`quality_status: approved`) の1データセットだけを含み、テストで検査する。Firestore には出題から外した行も残る
- 公開API (`/api/level/...`, `/api/questions/{id}`) は `generated_by` / `dataset` / `quality_status` を返さない
- Firestoreの複合インデックスで `level_id` + `category_id` の絞り込みに対応
- 投票データは `votes` コレクションで別途管理

---

### `levels` コレクション (旧: バックエンドは読まない)

JLPTレベルマスタ。メタ情報は出題スナップショットから組み立てるため、現在は使っていない。

```rust
struct Value {
    id: u32,       // レベルID (1-5)
    name: String,  // 表示名 ("N1"〜"N5")
}
```

---

### `categories` コレクション (旧: バックエンドは読まない)

カテゴリマスタ。メタ情報は出題スナップショットから組み立てるため、現在は使っていない。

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
    id: String,                 // ドキュメントID (下記)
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
- ドキュメントIDは `{user_id}_{question_id}_{sub_question_id}`。同じ小問の誤答は上書き (upsert) される
- 1ユーザーにつき最新200件まで残し、古いものは誤答のたびに消す
- 問題が出題中にもFirestoreにもなくなった記録は、履歴の取得時に消す (問題の確認に失敗したときは消さない)
- 管理者が問題を削除すると、その問題の記録も同じリクエストの中で消す
- `user_id` + `answered_at` でユーザー別の回答履歴をソート取得
- `is_correct` フィールドで不正解のみの絞り込みが可能

### `user_stats` コレクション

ユーザー別の累計。ドキュメントキーは `user_id`。回答のたびに読んで書き戻す
(読み取りに失敗したときは書かない)。

```rust
struct UserStatsDoc {
    user_id: String,
    total_answers: u32,
    total_correct: u32,
    levels: HashMap<String, LevelStatsEntry>, // キーは "N1"〜"N5"
}
struct LevelStatsEntry {
    total: u32,
    correct: u32,
    categories: HashMap<String, CategoryStatsEntry>, // キーはカテゴリ名
}
struct CategoryStatsEntry { total: u32, correct: u32 }
```

### `reports` コレクション

ユーザーによる問題の報告。ドキュメントキーは `{question_id}_{user_id}`
(同じユーザーの二重報告は ALREADY_EXISTS で検出し 409 を返す)。

```rust
struct QuestionReport {
    question_id: String,
    user_id: String,
    reported_at: i64,   // Unixタイムスタンプ
}
```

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
