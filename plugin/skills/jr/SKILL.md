---
name: jr
description: 読みづらかった直前の応答を ja-readability に送る(/jr、2 つ前の応答なら /jr 2)。
disable-model-invocation: true
argument-hint: "[何個前の応答か]"
---

<!--
いつもは、同梱の hook(hooks/hooks.json の UserPromptExpansion)が `jr send --hook` を流して
展開を止めるので、この本文はモデルに届かない(トークンを使わない)。
この本文が使われるのは、hook が使えない環境だけ。`jr` が PATH に無ければ、次の行は失敗する。
-->

!`jr send --session "${CLAUDE_SESSION_ID}" --args "$ARGUMENTS"`

上のコマンドの出力を、そのまま 1 行で伝えるだけにしてください。ほかには何も書かず、道具も使わないでください。
