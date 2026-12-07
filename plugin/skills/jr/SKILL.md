---
name: jr
description: 読みづらかった直前の応答を ja-readability に送る(/jr。2 つ前の応答なら /jr 2 だが、hook が使えない環境では引数は使えず、直前の応答だけを送る)。
disable-model-invocation: true
---

<!--
いつもは、同梱の hook(hooks/hooks.json の UserPromptExpansion)が `jr send --hook` を流して
展開を止めるので、この本文はモデルに届かない(トークンを使わない)。
この本文が使われるのは、hook が使えない環境だけ(引数はシェルに渡さないので、直前の応答だけを送る)。`jr` が PATH に無ければ、次の行は失敗する。
-->

!`jr send --session "${CLAUDE_SESSION_ID}"`

上のコマンドの出力を、そのまま 1 行で伝えるだけにしてください。ほかには何も書かず、道具も使わないでください。
