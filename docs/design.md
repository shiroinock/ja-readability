# 設計(要約)

読みづらかった Claude の応答を画面に送り、コメントから直し案を作り、確定した指摘から
Claude への書き方のルールを育てる仕組みの設計です。この文書は公開用に、例をすべて作り物
(架空のリポジトリ `example-app`、架空の関数 `parseDate`)にしてあります。

## 1. 全体の形

```text
Claude Code / Orca のチャット                    ja-readability
┌─────────────────────────┐   /jr               ┌──────────────────────────────┐
│ 読みづらい応答           │ ───────────────▶   │ jr send(CLI)                 │
│ UserPromptExpansion hook │  session_id,        │  transcript を写す、受け箱に置く │
└─────────────────────────┘  transcript_path     └──────────────┬───────────────┘
                                                                ▼
                                                 ┌──────────────────────────────┐
                                                 │ jr(gpui + lievre の画面)       │
                                                 │  範囲コメント・直し案・差分・確定 │
                                                 └──────┬──────────────┬────────┘
                       claude -p --resume … --fork-session │              │ 承認したときだけ書く
                                                        ▼              ▼
                                  元の会話を分岐した Claude     ~/.claude/ja-readability.md
```

- 画面は [lievre](https://github.com/shiroinock/lievre)(gpui)の上に作る。足りない部品は lievre に足す。
- データは `$XDG_DATA_HOME/ja-readability/` に全体で 1 つ置く。リポジトリには入れない。
- アプリが `~/.claude` に書くのは、`ja-readability.md` の全体と、`CLAUDE.md` の末尾の `@` の 1 行だけ。
  差分を見せ、ユーザーが承認したときだけ書く。

## 2. やり取りの流れ

1. **送る**:`/jr`(2 つ前なら `/jr 2`)。状態は「下書き」。
2. **範囲にコメントする**:本文の範囲を選び、「何がわからないか」を書く。
3. **直し案を頼む**:元の会話を分岐した Claude が、本文・範囲・コメントを受けて直し案を返す。
4. **差分を読む**:前の版と直し案の差分と、コメントごとの Claude の答えを見る。
5. **また頼むか、確定する**:足りなければ 3 に戻る。確定すると、元の本文・版ごとのコメント・最後の直し案が 1 件の指摘になる。
6. **ルールに取り込む**:確定した指摘から、ルールの案を作る。

Claude が元の会話の中に事実を見つけられないときは、事実を作らずに `〔要確認:◯◯〕` と書き、理由を添える。

## 3. 入口

- コマンド `/jr` をスキルとして置き、`UserPromptExpansion` の hook(`jr send --hook`)で拾って展開を止める。
  モデルには何も渡らないので、トークンを使わない。
- hook の入力の `session_id`・`transcript_path`・`cwd`・`command_args` を読み、transcript の最後の応答を取る。
  「応答」は、直前のユーザーの発言のあとで、最後の道具の結果より後に続く text ブロック
  (作業の途中の独り言ではなく、読み手が最後に読む部分)。
- 送るときに transcript を `transcripts/` に写す(元が `cleanupPeriodDays` で消えても分岐できるように。上限は既定 20 MB)。
- 受け箱:`inbox/<id>.json` を一時ファイルから rename で置く。ソケットにしないので、アプリが起きていなくても送れて、送った物が消えない。
- Claude Code の外(claude.ai のチャットなど)は、画面に本文を貼って作る。元の会話が無いので、直し案は会話を分岐せずに作る。

## 4. 指摘の保存の形

1 件 = 1 ファイル(`findings/<年>/<id>.json`)。同じフォルダの一時ファイルに書いて rename で置き換え、
知らない項目は `flatten` で持って書き戻すときに消さない。

```json
{
  "version": 1,
  "id": "2026-12-07-0042",
  "status": "confirmed",
  "source": "claude-code",
  "project": { "name": "example-app", "cwd": "/work/example-app", "branch": "main" },
  "session": {
    "sessionId": "…", "messageUuid": "…",
    "transcript": "transcripts/<sessionId>.jsonl",
    "claudeVersion": "2.0.0", "model": "claude-example"
  },
  "original": "それを直したので、上記の問題は解消されました。",
  "rounds": [
    { "n": 1, "text": "(元の本文)", "comments": [
        { "id": "c1", "range": { "start": 0, "end": 12 },
          "quote": { "exact": "それを直した", "prefix": "", "suffix": "ので" },
          "body": "「それ」が何を指すのかわからない",
          "createdAt": "2026-12-07T10:02:11+09:00" } ],
      "generated": null },
    { "n": 2, "text": "(直し案)", "comments": [],
      "generated": { "at": "…", "backend": "claude-cli", "model": "…",
        "answers": [{ "comment": "c1", "reply": "…", "status": "filled" }] } }
  ],
  "tags": ["指示語"],
  "suggestedTags": ["指示語", "主語省略"],
  "note": "対象の関数名を添えるだけで読める",
  "confirmedAt": "…",
  "appliedIn": []
}
```

- 範囲は、その版の本文の UTF-8 のバイトの位置と、引用(`exact`・`prefix`・`suffix`)の両方で持つ。位置がずれたときは引用で引き直す。
- `status` は `draft`・`generating`・`failed`・`confirmed`・`discarded`。
- `answers[].status` は `filled`(元の会話から補った)・`unknown`(見つからず `〔要確認〕` にした)・`declined`。
- `tags` はユーザーが確定したタグ、`suggestedTags` は確定の画面で Claude が出した案。案の当たり外れはこの 2 つを比べて見る。
  案が届かなかった指摘(失敗・届く前に確定)と古いファイルには `suggestedTags` が無い。空の配列は「当てはまるタグが無い」という案。

## 5. 直し案の作り方

毎回、元の会話から分岐する。分岐した会話は保存しない。前の版とコメントは毎回プロンプトに入れる。

```sh
claude -p --resume <transcript の写し> --fork-session --no-session-persistence \
  --output-format json --json-schema "$(cat rewrite.schema.json)" \
  --tools "Read,Grep,Glob" --strict-mcp-config --permission-mode dontAsk --setting-sources user --max-turns 8 --model <モデル> "<プロンプト>"
```

分岐した会話には、読むだけの `Read`・`Grep`・`Glob` を渡し、MCP サーバーは読み込まない(`--strict-mcp-config`)。
`--tools` は組み込みの道具しか絞らないので、これが無いと、本文に仕込まれた指示でユーザーが許可済みの MCP の道具が呼ばれうる。
元の会話で MCP の道具を使っていても、その呼び出しと結果は transcript に残っているので、分岐した先で読める(2.1.347 で確かめた)。

`claude`(Claude Code の CLI)で次を確かめた(2.1.337)。

- `-p --resume <id> --fork-session --no-session-persistence` は組める。元の transcript には何も足されず、新しい transcript も残らない。
- 写した transcript のパスを `--resume` に渡して分岐できる(別の cwd からでもよい)。
- `--append-system-prompt` は、分岐した先で効いた形跡が無い。指示はすべてユーザーのプロンプトに書く。

## 6. ルール

- 正本は構造化したデータ(`rules.json`)で、`~/.claude/ja-readability.md` はそこから毎回作り直す。
  ルールは `instead`(代わりにどうするか)・`reason`(理由の一文)・`bad`・`good` を必須にする。
- 取り込みの流れ:案を作る(LLM)→ 整える(まとめる・言い換える・ぶつかりを探す)→ 検査(機械と LLM)→ 画面で承認 → 書き出す。
- 例の試験:良い例はどのルールにも引っかからず、悪い例は自分のルールに引っかかる。
- 機械で判定できるものは検査器(Rust、textlint)、できないものは LLM の判定にする。
- 書き出すときは差分を見せ、承認してからバックアップを残して置き換える。前に書いたものと違えば(手で直された)上書きしない。

## 7. 作る順番

| 段 | 中身 |
|---|---|
| 0 | 試し:`claude -p --resume … --fork-session` の組み合わせを確かめる(済) |
| 1 | core:指摘の保存、transcript の読み方、`jr send`、受け箱。プラグイン(`/jr` と hook) |
| 2 | lievre:本文の表示と範囲の選択・スレッドのカード・書いて送る欄 |
| 3 | 画面:一覧・本文にコメント・直し案を頼む・確定(MVP) |
| 4 | lievre:文章の差分・年表。画面:直し案の差分と年表 |
| 5 | ルール:`rules.json`、手で整えたルールの書き出し |
| 6 | 検査:検査器・textlint・例の試験の表 |
| 7 | 取り込み:案を作る・整える段・LLM の判定 |
| 8 | 統計と、API の差し替え(任意) |

### タグの案(段 7 の先頭で作った)

確定の画面を開くと Claude がタグの案を出し、ユーザーは足す・外すだけで確定する。

- 呼び出し:元の会話を分岐しない新しい呼び出し。組み込みの道具は渡さず、MCP サーバーも読み込まず、データのフォルダで流す。

  ```sh
  claude -p --no-session-persistence --output-format json --json-schema <schema> \
    --tools "" --strict-mcp-config --permission-mode dontAsk --setting-sources user --max-turns 4 --model sonnet
  ```

  `--setting-sources user` なので、project と local の hook は動かない。user の hook は動く。
- 渡す物:元の本文、すべての版のコメントと Claude の答え、確定する版の本文。コメントは指摘の読みにくさを表すので、
  最後の版だけでなく前の版の分も渡す。
- 選べるタグ:初期のタグと `config.toml` の `[tags] extra` だけ。JSON Schema の `enum` で縛り、候補の外の答えは捨てる。
- 待つ時間は 90 秒まで。起動できない・時間切れ・形が違うときは案を出さず、手で選ぶ。確定は止めない。
  画面を離れるか確定すると、待っている呼び出しを止める。
- 待つ間にユーザーが触ったタグは、あとから届いた案で変えない。
- 構造化した答えをもらう呼び出し(`ClaudeCli::structured`)は、この先の取り込みの案づくりと判定でも使う。

- 段 6 は 2 つに分ける:6-a は core と CLI(検査の枠・検査器・textlint・`jr rules test`)、6-b は画面(lievre に Table を足してから、検査の結果の表)。

### LLM の判定(段 7 の続き。取り込みの PR-1)

機械で判定できないルール(`check: {"kind":"llm"}`)を、`jr rules test --judge` と `core::judge` が判定する。

- 呼び出し:タグの案と同じ形(元の会話を分岐しない・`--tools ""`・`--strict-mcp-config`・`--setting-sources user`・`--no-session-persistence`・JSON Schema)。モデルは Sonnet。
- 1 回の呼び出しに、1 つのルールと本文を最大 20 件まとめて渡す(設計の当初は 1 本ずつ)。
  例の試験は「良い例 × 全ルール」なので、1 本ずつだと呼び出しが LLM ルール × 例の数になる。
  まとめる向きの誤差(ほかの本文に引きずられる)は、作り物の例で「まとめて」と「1 本ずつ」を比べて測った(PR の本文)。
- 答えは本文ごとに `{violated, quotes, reason}`。位置は LLM に数えさせず、引用を本文から探してバイトの範囲に直す(見つからなければ本文全体)。
- 控え:`$XDG_CACHE_HOME/ja-readability/judgements.json`。キーは「ルールの `title`・`instead`・`reason`・`bad`・`good`、モデル、プロンプトの版、本文」のハッシュ。
- 失敗(起動できない・使用量の上限・時間切れ・形が違う)は、その本文の判定を「検査できず」にして、ほかの検査は続ける
  (`jr rules test --judge` で `claude` を見つけられなければ、警告を出して、LLM のルールだけ「検査できず」にする)。
  起動できない・使用量の上限・取り消しのとき、時間切れが 2 回続いたときは、残りの呼び出しもしない。失敗は控えない。
- LLM のルールは、他のルールの悪い例を判定しない(結果を使わないため)。自分の悪い例と、すべての良い例だけを聞く。
- `--setting-sources user` なので、project と local の hook は動かない(user の hook は動く)。

### ルールの案づくり(段 7 の続き。取り込みの PR-2)

確定した指摘から、ルールの「案」を作り、採った案だけを `rules.json` に当てる。書き出しは段 5 のまま。

- 呼び出し:タグの案と同じ形(元の会話を分岐しない・`--tools ""`・`--strict-mcp-config`・`--setting-sources user`・`--no-session-persistence`・JSON Schema)。モデルは Sonnet。指摘 1 件につき 1 回、同時に 3 件まで。1 件の失敗で、ほかの指摘は止めない。
- 渡す物:元の本文、すべての版のコメントと Claude の答え、最後の版の本文、今のルールの一覧(id・title・instead・pinned)。
- LLM は `rules.json` を書かない。「提案の一覧」(最大 3 件)を返し、アプリが機械で当てる。
  `op` は `add`・`merge`・`rewrite`・`addExample`・`remove`。`targets` に対象の id、`rule` に新しい中身、`example` に例を入れる。
  新しいルールの `id`(`R` の最大の番号 + 1)・`from`(もとの指摘)・`tags`(指摘のタグ)は LLM に決めさせない。
  `check` は `llm` か作り込みの検査器の名前か `none` だけ(textlint は手で足す)。
- 当てられない形の案(対象が無い・足りない項目・`reason` が一文でない・上限を超える)は捨て、理由を出す。固定のルールを変える案は残し、採るときに理由を求める(整える段)。
- 「例を足す」(`addExample`)は、ルールの `testExamples`(任意の項目)に入り、例の試験にだけ使う。`ja-readability.md` には書かない。
  ルールは Claude に読ませる例を 1 組(`bad`・`good`)だけ持つため。`merge` では、まとめた元のルールの例が `testExamples` に移る。
- 採る(`adopt`)と、`rules.json` の版を 1 つ上げ、元のファイルを `backups/` に残して置き換える。案ファイルの版と違えば採らない。
  固定のルールを変える案は、理由(`--reason`)があるときだけ当てる(整える段)。`remove` は `--all` で採らない(`--pick` で番号を選ぶ)。採る前に `rules.json` の版が変わっていたら置き換えない。新しい id は、採り始める前の最大の番号より大きくする(途中で落としたルールの id を使い回さない)。単独でも当てられない案(ルール数・長さの上限など)は、案づくりで捨てる。
- 案は保存しない(`--out` のファイルが手元に残るだけ)。

### ルールを整える段(段 7 の続き。取り込みの PR-3)

`jr rules draft` の案を、案を当てたルール全体で整えてから採る(設計 6.3)。

- 流れ:案を順に当てたルール(`refine::simulate`。落とす案も、すべて採った状態として当てる。`add` には当てたときの `id` を案に書き込み、採る案を選んでも `id` がずれない)→ 機械の確かめ → LLM 1 回 → ファイルに書く。
- 機械の確かめ(`Refinement`):`Rules::validate` の指摘と `instead` が「〜しない」で終わるもの(警告。`validate` には入れない)、案を当てたあとの大きさ、
  例の試験の表からの「ぶつかり」(あるルールの良い例が、別のルールの検査に引っかかる)とそれ以外の不一致の数。
  LLM のルールの判定は、`--judge` を付けたときだけ流す(呼び出しの数を先に出す)。
- LLM:元の会話を分岐しない新しい呼び出し(`ClaudeCli::structured`、Sonnet、180 秒まで)を 1 回。案を当てたルール全体・ぶつかり・警告を渡し、
  merge・rewrite・remove だけ最大 5 件を返させる(新しいルールは足さない)。当てられない案・重なる対象は捨てる。
  整える案は今のルールの検査をそのまま残す(`apply` が残す)。失敗しても案づくりの結果は残る(経過に書く)。
- 案の `needs`:対象と、案が頼っているルール(`basis`。落とす案は、含んでいるルールが必須)を作った(変えた)案の番号(複数あればすべて)。採るときは、`needs` の案も一緒に選ぶ(番号順に当てる)。`--all` は、採らない案を前提にする案も採らない。
- 案を当てる途中は、ルール数・長さの上限で案を飛ばさない(採る組で最後に収まればよい)。上限を超えたまま残れば、警告に出る。言い換えた(`rewrite`)・まとめた(`merge`)ルールの前の例は、指摘から作った案では試験の例に残し、整える段の案(`refine`)では残さない(ぶつかりを解くために変えた例が、試験で落ち続けるため)。固定のルールをまとめたルールは、固定のままにする。
- 固定のルールを変えた理由は、置き換える前に記録の置き場を開いて(書けることを確かめて)から置き換え、置き換えたあとに書く。書けなければ、終了コードを 0 にしない。
- `LLM のルールを判定できなかった` ときは、判定を流したことにしない(`judged: false` と経過)。
- 固定(`pinned`)のルールを変える案(`merge`・`rewrite`・`remove`・`addExample`)は、案づくり・整える段では捨てず、目立つ注意の行で出す。採るには `--reason 番号=理由` が要り、
  理由は `rules/changes.jsonl` に追記する(`apply_with`)。理由の無い案は、`--all` でも採らない。

### ルールの取り込みの画面(段 7 の続き。取り込みの PR-4。画面 05)

一覧の「ルールの取り込み」から入る。CLI(`draft`・`refine`・`adopt`・`export`)と同じ処理を `import_flow` で共有し、画面は呼ぶだけにする。

- 流れ:取り込める指摘(`import::importable`)を選ぶ → 案づくり(指摘の数だけ `claude`)と整える段(機械の確かめ + LLM 1 回。LLM のルールの判定は流さない)を 1 つの仕事として別スレッドで流す → 案を 1 件ずつ採る/採らない → 差分を承認して書き出す。
  待つ間は経過時間を出す。「一覧へ戻る」・窓を閉じると、仕事は `CancelHandle` で止める。失敗は選びの画面に戻して出し、選びは残す。案は保存しない(画面を閉じたら消える)。
- 既定の選び:CLI の `--all` と同じ(`import_flow::default_picks`)。落とす案と、理由の無い固定のルールを変える案、それらを前提にする案は採らない。
  案を採ると前提の案も採り、外すとそれを前提にする案も外す(`import_flow::toggle`)。
- 差分:採る案を当てた rules.json(版を 1 つ上げる)から `export::plan` を作り、`Plan::changes`(ファイルごとの前と後)を lievre の `UnifiedDiff` で出す。選びを変えるたびに作り直す。
  ルールの数・長さの上限を超える、書き出し先が手で直されているなどで当てられないときは、差分でなく理由を出し、承認を押せなくする。
- 固定のルールを変える案は赤く出し、採るなら理由の欄を出す。理由が空の間は承認を押せない。理由は `rules/changes.jsonl` に残る(`import_flow::commit`)。
- 承認:rules.json を読み直して版が案を作ったときと同じか確かめ、採った案を当て直し、書き出しの差分が承認した差分と同じか確かめてから、
  rules.json を置き換え(`backups/` に元を残す)→ 固定のルールの理由を追記 → ja-readability.md と CLAUDE.md を書き出す。
  rules.json を置いたあとで書き出しに失敗したら、そのことを出して `jr rules export` のやり直しを案内する。
- 「LLM のルールも検査して整え直す」:案づくりをやり直さず、整える段を判定つきで流す(呼び出しの数を先に出す)。選びは作り直す。

## 8. リポジトリの決まり

- 公開のリポジトリなので、指摘・ルールの中身・会話の写し・非公開のリポジトリの名前と手元のパスは入れない。試験の例は作り物にする。
- Nix:`flake.nix`・`flake.lock`・`package.nix`。ビルド中にネットワークへ出ず、設定・データ・キャッシュは XDG に置き、`claude` はユーザーの物を `PATH` から使う。
