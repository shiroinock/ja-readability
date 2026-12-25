# ja-readability

Claude の応答が読みづらかったとき、その応答を `/jr` ひとつで手元に送り、
「ここで何がわからないか」をコメントして直し案をもらい、確定した指摘から
Claude への日本語の書き方のルールを育てるための道具です。

指摘を送って保存し、一覧で絞り込めます。本文の範囲にコメントを書き、直し案を頼めます。
設計は [docs/design.md](docs/design.md)。

## 使い方

```sh
nix run github:shiroinock/ja-readability
```

インストール済みなら、`jr` を引数なしで起動すると指摘の一覧が開きます。

### Claude Code から送る(`/jr`)

1. `jr` を `PATH` に置きます(`nix profile install github:shiroinock/ja-readability` など)。
2. このリポジトリの `plugin/` を Claude Code のプラグインとして入れます
   (開発中は `claude --plugin-dir ./plugin`)。
3. 読みづらい応答のあとで `/jr` と打ちます。2 つ前の応答なら `/jr 2`。

`UserPromptExpansion` の hook が `jr send --hook` を流して展開を止めるので、
**モデルには何も渡らず、トークンを使いません**。画面に出るのは
`ja-readability に送った(2026-12-07-0042)` の 1 行だけです。
hook が使えない環境のために、スキル(`plugin/skills/jr/SKILL.md`)は
`jr send --session …` を流す形の控えにもなっています(こちらは 1 ターン分のトークンを使います)。

Orca のチャットの中身も Claude Code なので、同じ入口が使えます。

### 直し案を作る

指摘の本文で範囲を選び、コメントを送って「直し案を作る」を押します。
アプリは実際に `claude` を呼び、毎回元の会話から分岐して直し案を作ります。
直し案の作成にはトークンを使い、分岐した会話は保存しません。
モデルは設定ファイルの `[rewrite]` の `model` で指定できます。
省略すると Claude Code の既定のモデルを使います。

直し案を作る呼び出しで使える道具は `Read`・`Grep`・`Glob` だけで、MCP サーバーは読み込みません。
元の会話で MCP の道具を使っていた場合、その結果は読めますが、呼び直すことはできません。

Claude Code 2.1.346 で、`--setting-sources user` を指定すると元のプロジェクトで起動しても、
プロジェクトとローカルの設定の `UserPromptSubmit`・`SessionStart` フックが動かず、
OAuth で認証して会話の写しから分岐できることを確認しました。
ユーザー設定のフックは動きます。会話なしで作り直す場合にも同じ設定を使います。

### 指摘を確定する

指摘を送ったら、本文にコメントを書いて直し案を頼みます。
最後の版を読み、上の「確定する」を押すと、タグとひとことを添えて指摘を保存できます。
確定の画面を開くと、アプリが `claude`(Sonnet)を呼んでタグの案を作り、案のタグを選んだ状態にします。
足す・外すで直して確定してください。案の作成にはトークンを使います。作れなかったときは手で選びます。
案と確定したタグは、当たり外れを見られるように両方とも指摘に残ります。
タグの候補は設定ファイルの `[tags]` に `extra = ["用語"]` のように書いて追加できます。
要確認の箇所が残っていても確定できます。確定した指摘は一覧から開いて、最後の版と保存内容を読めます。

### CLI

```sh
jr send --session <セッションの id> [--back 2]   # transcript を ~/.claude/projects/ から探して送る
jr send --transcript <.jsonl> [--cwd <dir>]       # transcript のパスを直接渡す
jr inbox                                           # 受け箱に置かれた物を出す
```

## ルール

ルールの正本は `rules.json` です。`version` に版番号、`budget` に
`maxRules` と `maxChars`、`rules` にルールを並べます。各ルールに
`id`、`title`、代わりにどう書くかを示す `instead`、一文の `reason`、
悪い例の `bad`、良い例の `good` を書きます。たとえば `parseDate` の
入力形式を説明するルールなら、良い例に「`parseDate` は YYYY-MM-DD 形式を受け取ります」と書けます。

```sh
jr rules init --from example-rules.json
jr rules check
jr rules test
jr rules export
```

`jr rules test` は、ルールと確定した指摘から取り出した良い例・悪い例を検査します。
良い例は全ルールに、悪い例は例を持つルールに照らし、不合格があれば終了コード 1 を返します。
`--format json` は例、判定、指摘箇所のバイト範囲を出します。
アプリの指摘一覧にある「ルール検査」でも、検査の結果と精度を確認できます。
表の行を選ぶと落ちた例と理由が開き、「流し直す」で現在のルールと指摘を読み直します。
`check` に指定できる検査の例を示します。

| 種類 | `check` の例 |
|---|---|
| 作り込み | `{"kind":"builtin","name":"arrow-only-bullet"}` |
| 作り込み | `{"kind":"builtin","name":"sentence-length","options":{"max":80}}` |
| 作り込み | `{"kind":"builtin","name":"comma-count","options":{"max":3}}` |
| 作り込み | `{"kind":"builtin","name":"english-outside-code","options":{"allow":["parseDate"],"allow_acronyms":true}}` |
| textlint | `{"kind":"textlint","rule":"ja-technical-writing/sentence-length","options":{"max":80}}` |
| LLM | `{"kind":"llm"}`（`jr rules test --judge` で判定） |

`llm` のルールは、`jr rules test --judge` を付けたときだけ、`claude` を呼んで判定します
（呼ぶ回数を先に標準エラーに出します）。ルール 1 つにつき、本文を最大 20 件まとめて 1 回で聞き、
答えは `$XDG_CACHE_HOME/ja-readability/judgements.json` に控えます。ルールの文やモデルが同じなら聞き直しません（控えには、判定した本文からの引用と理由が入ります）。
`--judge` が無いとき、判定できない `llm` のルールは「検査できず」と表に出ます。

### 確定した指摘からルールの案を作る

```sh
jr rules draft --all --out proposals.json      # まだ取り込んでいない確定した指摘すべて(--finding <id> で指定もできる)
jr rules adopt proposals.json --pick 1,3       # 採る案の番号(--all で全部)
jr rules export                                # 書き出しは今までどおり
```

`draft` は指摘 1 件につき `claude` を 1 回呼び(同時に 3 件まで)、案を番号つきで出して `--out` のファイルに書きます。
案は「足す」「まとめる」「言い換える」「例を足す」「落とす」の 5 種類で、`rules.json` は変わりません。
`adopt` は採った案を番号順に当て(`--pick` に書いた順ではありません)、`rules.json` の版を 1 つ上げます(元のファイルは `backups/` に残ります)。
`--all` は「落とす」案と、理由の無い固定のルールを変える案を採りません(番号で選びます)。案を作ったあとに版が変わっていたら採りません。`--out` に `rules.json` は指定できません。
「例を足す」は、`rules.json` の `testExamples`(例の試験にだけ使う悪い例・良い例)に入り、`ja-readability.md` には書かれません。

案を採る前に、案を当てたルール全体を整えられます(`claude` を 1 回呼びます)。

```sh
jr rules refine proposals.json --out refined.json [--judge] [--no-llm]
jr rules adopt refined.json --pick 1,3 --reason 3=固定のルールを言い換える理由
```

- 機械の確かめ: `instead` が「〜しない」で終わっていないか、`reason` が一文か、ルールの数・長さの上限に収まるか、
  例の試験の「ぶつかり」(あるルールの良い例が、別のルールの検査に引っかかる)。LLM のルールのぶつかりは `--judge` を付けたときだけ見ます。
- LLM(`--no-llm` で省けます): 案を当てたルール全体を見て、まとめる・言い換える・落とす案を最大 5 件、案の末尾に足します。
  新しいルールは足しません。足した案は、前の案が作ったルール(対象、または「頼るルール」。落とす案は、含んでいるルールを名指しします)に頼ることがあり(`前提の案`)、その案も一緒に採らないと採れません。
- 固定(`pinned`)のルールを変える案(まとめる・言い換える・落とす・例を足す)は、採るときに `--reason 番号=理由` が要ります。
  理由は `rules/changes.jsonl`(1 行 1 件: 版・日時・案・理由)に追記されます。

アプリでは、指摘一覧の「ルールの取り込み」で同じことができます。確定した指摘を選ぶと、案づくりと整える段を流し、
案を 1 件ずつ採る・採らないで選び、`ja-readability.md` と `CLAUDE.md` の差分を確かめて「差分を承認して書き出す」を押すと、`rules.json`(版を 1 つ上げます)と書き出しまで行います。
固定のルールを変える案は赤く出て、理由を書かないと承認できません。

英単語の検査では、`config.toml` の共通の許可リストも使います。

```toml
[checks]
allow = ["PR", "CI", "API"]
```

Nix でインストールした `jr` は、同梱の textlint、技術文書向けのルール、`prh` を使います。
`JR_TEXTLINT` で実行ファイルを指定でき、Nix 以外で未指定の場合は `PATH` を探します。
`prh` の `rulePaths` などの相対パスは、`rules.json` のあるフォルダーが基準です。
辞書はそのフォルダーに置くか、絶対パスで指定します。
実行できない検査や未対応の検査は表に表示します。

正本を置き換える場合は `init --force` を指定します。置き換える前の正本はバックアップに残ります。
`export` は差分を表示し、承認後に `ja-readability.md` を書き出します。
`CLAUDE.md` には読み込み行が無いときだけ末尾に 1 行を追加します。
書き換える既存ファイルはバックアップに残します。シンボリックリンクがあれば、リンク先をバックアップして更新します。
既存の `ja-readability.md` が今回の出力と一致する場合は、必要に応じて控えだけを更新します。
一致せず、書き出しの控えでも確認できない場合は上書きを止めます。別の名前に移すなどしてからやり直してください。読み込み行の重複や似た行がある場合は、
`CLAUDE.md` の対象行を整理してください。

書き出し先は既定で `CLAUDE_CONFIG_DIR`、または `~/.claude` です。
`--claude-dir <フォルダー>` で変更できます。標準入力と標準エラーの両方が端末なら、標準エラーに確認の問いを出します。
非対話で書き出す場合は `--yes` を指定します。

## データの置き場

すべて XDG に置き、Nix の store には書きません。

| 場所 | 中身 |
|---|---|
| `$XDG_DATA_HOME/ja-readability/findings/<年>/<id>.json` | 指摘 1 件 = 1 ファイル |
| `$XDG_DATA_HOME/ja-readability/transcripts/<session_id>.jsonl` | 送ったときに写した会話(直し案を元の会話から作るため) |
| `$XDG_DATA_HOME/ja-readability/inbox/<id>.json` | 受け箱(画面のアプリが開く物の知らせ) |
| `$XDG_DATA_HOME/ja-readability/rules/rules.json` | ルールの正本 |
| `$XDG_DATA_HOME/ja-readability/backups/` | 置き換える前のファイル |
| `$XDG_STATE_HOME/ja-readability/export.json` | 書き出した Markdown の実体のパスごとのハッシュと版 |
| `$XDG_CONFIG_HOME/ja-readability/config.toml` | 設定(`[transcript] max_bytes` など) |

**指摘・ルール・会話の写しには、手元のリポジトリの内容が入ります。このリポジトリには入れません**
(`.gitignore` が `*.jsonl`・`findings/`・`rules.json` などを除いています)。
`~/.claude/projects/` の transcript は読むだけで、書き換えません。

## 開発

```sh
nix develop            # cargo・rustfmt・clippy が入る
cargo test --workspace
nix build              # checkPhase で cargo test --workspace も流れる
nix flake check
```

通常の試験は、`claude` を呼ばず、会話の例もすべて作り物です(ネットワークには出ません)。

実際の Claude Code で分岐から保存までを手動で確かめるには、認証済みの `claude` を `PATH` に置き、
`JR_REAL_CLAUDE_E2E=1`、`JR_E2E_TRANSCRIPT` に作り物の会話の写し（JSONL）の絶対パス、
`JR_E2E_MESSAGE_UUID` に対象の応答の UUID を設定し、
`cargo test -p ja-readability-core --test real_claude real_claude_end_to_end -- --ignored` を実行します。
この試験は Claude Code に会話を渡し、トークンを使います。

画面の見た目を PNG に書き出す `--capture` は、作り物の指摘で一覧または指摘画面を描きます(通常のビルドには含みません)。gpui の画像の書き出しが対応しているのは今のところ macOS だけなので、Linux では動きません。

```sh
cargo run --features capture -- --capture <フォルダ> [--page inbox|annotate|rewriting|failed|confirm] [--theme paper|ink]
```
