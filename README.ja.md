# vibe

Git Worktreeを簡単かつ超高速に管理するCLIツール。

[English](README.md) | [简体中文](README.zh.md)

## ドキュメント

📚 完全なドキュメントは [vibe.kexi.dev](https://vibe.kexi.dev) で閲覧できます

## 使い方

| コマンド                           | 説明                                                                     |
| ---------------------------------- | ------------------------------------------------------------------------ |
| `vibe start <branch> [options]`    | 新規または既存ブランチでworktreeを作成（冪等）                           |
| `vibe scratch [options]`           | `scratch/<timestamp>` 形式の自動命名 worktree を作成                     |
| `vibe jump <branch> [options]`     | ブランチ名で既存のworktreeにジャンプ（部分一致・ファジーマッチ対応）     |
| `vibe list [options]`              | worktreeをベースブランチ・経過時間・状態とともに一覧表示（`--json`対応） |
| `vibe rename <new-name> [options]` | 現在の worktree のブランチとディレクトリをリネーム                       |
| `vibe clean [options]`             | 現在のworktreeを削除してメインに戻る（未コミットの変更がある場合は確認） |
| `vibe home`                        | Worktreeを削除せずにメインに戻る                                         |
| `vibe trust`                       | `.vibe.toml`と`.vibe.local.toml`ファイルを信頼登録                       |
| `vibe untrust`                     | `.vibe.toml`と`.vibe.local.toml`ファイルの信頼を解除                     |
| `vibe verify`                      | 信頼ステータスとハッシュ履歴を検証                                       |
| `vibe config`                      | 現在の設定を表示                                                         |
| `vibe upgrade [options]`           | アップデートを確認しアップグレード方法を表示                             |
| `vibe doctor`                      | 古い nushell / PowerShell ラッパーがないか環境をチェック                 |

### 例

```bash
# 新しいブランチでworktreeを作成
vibe start feat/new-feature

# 既存ブランチを使用（またはworktreeが既に存在する場合も再実行可能）
vibe start feat/existing-branch

# 特定のブランチをベースにworktreeを作成
vibe start feat/new-feature --base main

# 既存のworktreeにジャンプ（完全一致、部分一致、ファジーマッチ）
vibe jump feat/new-feature
vibe jump login
vibe jump feli  # "feat/login" にファジーマッチ

# 名前を考えずに scratch worktree を作成（自動命名: scratch/<timestamp>）
vibe scratch

# 現在の scratch を正式名にリネーム（昇格）
vibe rename my-feature

# 作業完了後、worktreeを削除
vibe clean

# Worktreeを削除せずにメインに戻る
vibe home
```

### インタラクティブプロンプト

`vibe start`は以下の状況に対応します：

- **ブランチが既に他のworktreeで使用中の場合**: 既存のworktreeに移動するか確認します
- **同じworktreeが既に存在する場合**: 自動的に再利用します（冪等）
- **異なるブランチのディレクトリが存在する場合**: 以下の選択肢から選べます
  - 上書き（削除して再作成）
  - 再利用（既存ディレクトリを使用）
  - キャンセル

```bash
# ブランチが既に使用中の場合の例
$ vibe start feat/new-feature
ブランチ 'feat/new-feature' は既にworktree '/path/to/repo-feat-new-feature' で使用中です。
既存のworktreeに移動しますか? (Y/n)
```

### ベースブランチオプション

`--base`オプションは新しいブランチの開始点を指定します：

- **新規ブランチ**: 指定されたベース（ブランチ、タグ、またはコミット）からブランチを作成
- **既存ブランチ**: `--base`オプションは警告と共に無視される
- **無効なベース**: 指定された参照が存在しない場合はエラーで終了

デフォルトでは、`--base`はupstreamトラッキングを**設定しません**。明示的にupstreamを設定するには`--track`を使用します：

```bash
# upstreamトラッキングなし（デフォルト）
vibe start feat/new-feature --base origin/develop

# upstreamトラッキングあり
vibe start feat/new-feature --base origin/develop --track
```

### クリーンアップ動作

`vibe clean` は、worktreeディレクトリを同期的に削除する代わりに移動する高速削除戦略を使用します：

- **macOS**: Finderを通じてシステムのゴミ箱に移動（必要に応じて復元可能）
- **Linux**: XDGゴミ箱に移動（ファイルマネージャーから復元可能）
- **Windows**: ごみ箱に移動（必要に応じて復元可能）

これにより、worktreeのサイズに関係なく `vibe clean` が即座に完了します。

### グローバルオプション

| オプション        | 説明                   |
| ----------------- | ---------------------- |
| `-h`, `--help`    | ヘルプメッセージを表示 |
| `-v`, `--version` | バージョン情報を表示   |
| `-V`, `--verbose` | 詳細な出力を表示       |
| `-q`, `--quiet`   | 不要な出力を抑制       |

### コマンドオプション

#### Startオプション

| オプション         | 説明                                                             |
| ------------------ | ---------------------------------------------------------------- |
| `--base <ref>`     | 新規ブランチのベースブランチ/コミットを指定                      |
| `--track`          | `--base`使用時にupstreamトラッキングを設定                       |
| `--no-hooks`       | pre-startおよびpost-startフックをスキップ                        |
| `--no-copy`        | ファイルとディレクトリのコピーをスキップ                         |
| `--copy-untracked` | 無視されていない未追跡ファイルもコピー                           |
| `--copy-modified`  | ステージしていない変更がある追跡済みファイルもコピー             |
| `-n`, `--dry-run`  | 変更を加えずに実行内容を表示                                     |
| `-f`, `--force`    | 確認をスキップ（既存Worktreeへ移動、または競合Worktreeを上書き） |

#### Cleanオプション

| オプション        | 説明                           |
| ----------------- | ------------------------------ |
| `-f`, `--force`   | 確認プロンプトをスキップ       |
| `--delete-branch` | worktree削除後にブランチも削除 |
| `--keep-branch`   | worktree削除後にブランチを保持 |

#### Upgradeオプション

| オプション | 説明                                               |
| ---------- | -------------------------------------------------- |
| `--check`  | アップグレード方法を表示せずにアップデートのみ確認 |

## インストール

### Homebrew (macOS)

```bash
brew install kexi/tap/vibe
```

### npm (Node.js 18+)

```bash
# グローバルインストール
npm install -g @kexi/vibe

# またはnpxで直接実行
npx @kexi/vibe start feat/my-feature
```

> 注意: npmパッケージは、お使いのプラットフォーム向けのネイティブ`vibe`バイナリ（`@kexi/vibe-darwin-arm64`などのプラットフォーム別`optionalDependency`として自動的にインストールされます）を起動する薄いランチャーです。macOS (APFS)とLinux (Btrfs/XFS)で最適化されたCopy-on-Writeファイルクローニングは、そのバイナリに直接組み込まれています。

### Bun (1.2.0+)

```bash
# グローバルインストール
bun add -g @kexi/vibe

# またはbunxで直接実行
bunx @kexi/vibe start feat/my-feature
```

> 注意: BunはNode.jsと同じnpmパッケージを使用します — お使いのプラットフォーム向けのネイティブ`vibe`バイナリを起動します。

### mise

`.mise.toml`に追加:

```toml
[plugins]
vibe = "https://github.com/kexi/mise-vibe"

[tools]
vibe = "latest"
```

その後、インストール:

```bash
mise install
```

#### mise hooksでのシェル設定

[`mise activate`](https://mise.jdx.dev/getting-started.html#activate-mise)を使用している場合、
`[hooks]`を追加して[手動シェル設定](#セットアップ)をスキップできます:

```toml
[hooks]
enter = 'eval "$(vibe shell-setup)"'
```

### Nix

```bash
# 直接実行（一時的）
nix run github:kexi/vibe -- start feat/my-feature

# 永続インストール
nix profile install github:kexi/vibe
```

> 注意: NixパッケージはGitHub Releasesのビルド済みバイナリをSHA-256ハッシュで検証してインストールします。

### Linux

> **注意**: WSL2ユーザーは、使用しているディストリビューションに応じて以下のLinuxインストール方法を使用できます。

#### Ubuntu/Debian (.debパッケージ)

```bash
# x64
curl -LO https://github.com/kexi/vibe/releases/latest/download/vibe_amd64.deb
sudo apt install ./vibe_amd64.deb

# ARM64
curl -LO https://github.com/kexi/vibe/releases/latest/download/vibe_arm64.deb
sudo apt install ./vibe_arm64.deb

# アンインストール
sudo apt remove vibe
```

#### その他のLinuxディストリビューション

```bash
# x64
curl -L https://github.com/kexi/vibe/releases/latest/download/vibe-linux-x64 -o vibe
chmod +x vibe
sudo mv vibe /usr/local/bin/

# ARM64
curl -L https://github.com/kexi/vibe/releases/latest/download/vibe-linux-arm64 -o vibe
chmod +x vibe
sudo mv vibe /usr/local/bin/
```

### Windows

Windows（x64）に対応しています。npm からインストールすると、`@kexi/vibe`
ランチャーがプラットフォームに合ったバイナリパッケージ
`@kexi/vibe-win32-x64` を取り込みます：

```bash
npm install -g @kexi/vibe
```

> [!NOTE]
> Windows ではコピーオンライト（CoW）クローンは利用できず、worktree 作成時は
> 標準のファイルコピーにフォールバックします。それ以外は Linux / macOS と同じように
> 動作します。[WSL2](https://learn.microsoft.com/ja-jp/windows/wsl/) 上で上記の
> Linux 手順を使って実行することもできます（Btrfs ボリュームでコピーオンライトを
> 使いたい場合に便利です）。または Rust ツールチェーンでソースからビルドしてください
> （[手動ビルド](#手動ビルド)を参照）。

### 手動ビルド

```bash
cargo build --manifest-path rust/Cargo.toml -p vibe --release
# バイナリの出力先: rust/target/release/vibe
```

## セットアップ

シェルに以下を追加:

<details>
<summary>Zsh (.zshrc)</summary>

```bash
vibe() { eval "$(command vibe "$@")" }
```

</details>

<details>
<summary>Bash (.bashrc)</summary>

```bash
vibe() { eval "$(command vibe "$@")"; }
```

</details>

<details>
<summary>Fish (~/.config/fish/config.fish)</summary>

```fish
function vibe
    eval (command vibe $argv)
end
```

</details>

<details>
<summary>Nushell (~/.config/nushell/config.nu)</summary>

```nu
def --env --wrapped vibe [...args] {
    let out = (^vibe --eval-dialect nu ...$args)
    for line in ($out | lines) {
        if ($line | str starts-with "__VIBE_CD__") {
            cd ($line | str replace "__VIBE_CD__" "")
        } else {
            print $line
        }
    }
}
```

vibe 2.2.0 以降と nushell 0.83 以降が必要です。以前に貼り付けた `nu -c` を使うスニペットは
置き換えてください。あれは実際にはディレクトリを変更できておらず、フラグを伴うコマンドも
拒否していました。`--wrapped`（フラグを `...args` に通すため）と `for`（nushell は `each` の
クロージャ内での環境変更を破棄するため）の両方を残してください。

</details>

<details>
<summary>PowerShell ($PROFILE)</summary>

```powershell
function vibe { $out = & vibe.exe --eval-dialect powershell @args; if ($out) { Invoke-Expression ($out -join "`n") } }
```

vibe 2.2.0 以降が必要です。以前に貼り付けた `Invoke-Expression (& vibe.exe $args)` の
スニペットは置き換えてください。あれはシングルクォートを含むパスを正しく扱えず、
vibe が何も出力しないときにエラーを送出していました。

</details>

## 設定

### .vibe.toml

リポジトリルートに`.vibe.toml`ファイルを配置すると、`vibe start`時に自動実行されます。
このファイルは通常Gitにコミットされ、チームで共有されます。

```toml
# ファイルとディレクトリを元リポジトリからworktreeへコピー
[copy]
files = [".env"]
dirs = ["node_modules", ".cache"]

# 実行するコマンド
[hooks]
pre_start = ["echo 'Worktreeを準備中...'"]
post_start = [
  "pnpm install",
  "pnpm db:migrate"
]
pre_clean = ["git stash"]
post_clean = ["echo 'クリーンアップ完了'"]
```

初回は`vibe trust`で信頼登録が必要です。

#### Copy設定でのGlobパターン

`files`配列はglobパターンに対応しており、柔軟なファイル選択が可能です：

```toml
[copy]
files = [
  "*.env",              # ルートディレクトリの全.envファイル
  "**/*.json",          # 全JSONファイル（再帰的）
  "config/*.txt",       # config/内の全.txtファイル
  ".env.production"     # 厳密なパスも引き続き利用可能
]
```

**サポートされるパターン:**

- `*` - `/`以外の任意の文字にマッチ
- `**` - `/`を含む任意の文字にマッチ（再帰的）
- `?` - 任意の1文字にマッチ
- `[abc]` - ブラケット内の任意の文字にマッチ

**注意:**

- マッチしたファイルをコピーする際、ディレクトリ構造は保持されます
- 再帰的パターン（`**/*`）は、大規模リポジトリでは処理に時間がかかる場合があります
  - 可能な限り具体的なパターンを使用してください（例: `**/*.json`より`config/**/*.json`）
  - パターン展開はworktree作成時に1回だけ実行され、コマンド実行毎ではありません

#### ディレクトリコピー設定

`dirs`配列でディレクトリ全体を再帰的にコピーできます：

```toml
[copy]
dirs = [
  "node_modules",      # 厳密なディレクトリパス
  ".cache",            # 隠しディレクトリ
  "packages/*"         # 複数ディレクトリにマッチするGlobパターン
]
```

**注意:**

- ディレクトリは完全コピーされます（差分同期ではありません）
- Globパターンはファイルパターンと同様に動作します
- `node_modules`のような大きなディレクトリはコピーに時間がかかる場合があります

#### コピーパフォーマンスの最適化

Vibeはシステムに応じて最適なコピー戦略を自動選択します:

| 戦略        | 使用条件                               | プラットフォーム |
| ----------- | -------------------------------------- | ---------------- |
| Clone (CoW) | APFSでのネイティブclonefile()          | macOS            |
| Native      | ディレクトリコピー（Btrfs/XFSではCoW） | Linux            |
| Standard    | ファイルコピー、またはフォールバック   | 全て             |

**仕組み:**

- **ファイルコピー**: 単一ファイルの最高パフォーマンスのため、常にネイティブの`copyFile()`を使用
- **ディレクトリコピー**: 利用可能な最速の方法を自動使用:
  - APFSを使用したmacOS: ネイティブの`clonefile()`システムコール（バイナリに組み込み済み）を使用し、即座にCoWクローニング
  - Linux: 複数スレッドでコピーし、Btrfs/XFSではデータブロックを共有（CoW）
  - 上記の方法が失敗した場合（macOSでAPFS以外のボリュームを使う場合など）は、標準コピーにフォールバック

**メリット:**

- Copy-on-Writeは実際のデータではなくメタデータのみをコピーするため非常に高速
- 設定不要 - 最適な戦略が自動検出されます
- 自動フォールバックによりコピーは常に動作します

#### 事前クローン（prewarm）

`prewarm`を有効にすると、`vibe start`の完了後に`dirs`のクローンをバックグラウンドで作成しておきます。次の`vibe start`では、できあがったクローンを移動するだけで済みます（macOSとLinuxのみ）。個人の設定なので`~/.config/vibe/settings.json`に書き、自分のすべてのリポジトリに適用されます:

```json
{
  "version": 3,
  "copy": {
    "prewarm": true
  }
}
```

特定のリポジトリだけ変える場合は、そのリポジトリの`.vibe.local.toml`の`[copy]`に`prewarm`を書いてください。利用条件とディスク使用量は[`settings.json`のリファレンス](https://vibe.kexi.dev/ja/configuration/settings/#事前クローンprewarm-)、その他の`[copy]`オプションは[`.vibe.toml`のリファレンス](https://vibe.kexi.dev/ja/configuration/vibe-toml/)を参照してください。

### Worktreeパス設定

外部スクリプトを使用してWorktreeディレクトリパスをカスタマイズできます：

```toml
[worktree]
path_script = "~/.config/vibe/worktree-path.sh"
```

スクリプトは以下の環境変数を受け取り、絶対パスを出力する必要があります：

| 環境変数                | 説明                                | 例                 |
| ----------------------- | ----------------------------------- | ------------------ |
| `VIBE_REPO_NAME`        | リポジトリ名                        | `my-project`       |
| `VIBE_BRANCH_NAME`      | ブランチ名                          | `feat/new-feature` |
| `VIBE_SANITIZED_BRANCH` | サニタイズ済みブランチ名（`/`→`-`） | `feat-new-feature` |
| `VIBE_REPO_ROOT`        | リポジトリルートパス                | `/path/to/repo`    |

**スクリプト例:**

```bash
#!/bin/bash
echo "${HOME}/worktrees/${VIBE_REPO_NAME}-${VIBE_SANITIZED_BRANCH}"
```

### エディタサポート (JSON Schema)

Vibeは`settings.json`用のJSON Schemaを提供しており、自動補完とバリデーションが利用できます。`$schema`プロパティはvibeが設定ファイルを保存する際に**自動的に追加**されます。最新のエディタ（VS Code、IntelliJなど）は自動的に補完を提供します。

VS Codeの手動設定については、[settings.jsonドキュメント](https://vibe.kexi.dev/ja/configuration/settings/#json-schema)を参照してください。

### セキュリティ: ハッシュ検証

Vibeは`.vibe.toml`と`.vibe.local.toml`ファイルの整合性をSHA-256ハッシュを使って自動的に検証します。これにより、設定ファイルへの不正な変更を防ぎます。

#### 仕組み

- `vibe trust`を実行すると、Vibeは設定ファイルのSHA-256ハッシュを計算して保存します
- `vibe start`を実行すると、Vibeはハッシュをチェックしてファイルが変更されていないか検証します
- ハッシュが一致しない場合、Vibeはエラーで終了し、再度`vibe trust`を実行するよう求めます

#### ハッシュチェックのスキップ（開発用）

設定ファイル（`~/.config/vibe/settings.json`）でハッシュ検証を無効化できます:

**グローバル設定:**

```json
{
  "version": 3,
  "skipHashCheck": true,
  "permissions": { "allow": [], "deny": [] }
}
```

**ファイルごとの設定:**

```json
{
  "version": 3,
  "permissions": {
    "allow": [
      {
        "repoId": {
          "remoteUrl": "github.com/user/repo",
          "repoRoot": "/path/to/repo"
        },
        "relativePath": ".vibe.toml",
        "hashes": ["abc123..."],
        "skipHashCheck": true
      }
    ],
    "deny": []
  }
}
```

> **注意**: バージョン3ではリポジトリベースのトラスト識別を使用します。設定は初回ロード時にv2からv3へ自動移行されます。トラストは同じリポジトリのすべてのワークツリー間で共有されます。

#### ブランチ切り替え

Vibeはファイルごとに複数のハッシュ（最大100個）を保存するため、各ブランチのバージョンを一度信頼すれば、ブランチを切り替えても再度信頼登録する必要はありません。

#### セキュリティ上の考慮事項

trust機構は、信頼した設定ファイルが変更されていないことを検証します。ただし、以下の点に注意してください：

- **trustは意思表示**: `vibe trust`を実行すると、設定ファイル（含まれるフックコマンドを含む）をレビューし承認したことを宣言することになります。
- **フックは任意のコマンドを実行**: `hooks.pre_start`、`hooks.post_start`などで定義されたコマンドは、あなたのシェルで実行されます。Vibeはこれらのコマンドをサンドボックス化したり制限したりしません。
- **信頼する前にレビュー**: 特に自分が管理していないリポジトリでは、`vibe trust`を実行する前に`.vibe.toml`と`.vibe.local.toml`ファイルを必ずレビューしてください。
- **ハッシュ検証はマルウェア対策ではない**: ハッシュチェックは、既に信頼したファイルへの変更を検出するだけです。コマンド自体が安全かどうかは評価しません。

### .vibe.local.toml

`.vibe.local.toml`ファイルを作成すると、Gitにコミットされないローカル専用の設定上書きができます（自動的にgitignoreされます）。
開発者固有の設定に便利です。

```toml
# 共有フックをローカルコマンドで上書き・拡張
[hooks]
post_start_prepend = ["echo 'ローカルセットアップ開始'"]
post_start_append = ["npm run dev"]

# コピーするファイルを上書き
[copy]
files = [".env.local", ".secrets"]
```

### 設定のマージ

配列フィールドは以下の書き方に対応しています：

- **完全上書き**: フィールド名を直接使用（例: `post_start = [...]`）
- **先頭に追加**: `_prepend`サフィックスを使用（例: `post_start_prepend = [...]`）
- **末尾に追加**: `_append`サフィックスを使用（例: `post_start_append = [...]`）

`_prepend` / `_append`は`.vibe.local.toml`専用ではありません。単一ファイル内（`.vibe.toml`だけのリポジトリを含む）でも、実効値は`prepend + フィールド + append`になります：

```toml
# .vibe.toml のみ — .vibe.local.toml なし
[copy]
files = [".env"]
files_append = [".env.local"]

# 結果: [".env", ".env.local"]
```

各ファイルはまずこの方法で解決され、その後で`.vibe.local.toml`が共有ファイルの実効配列に対してマージされます（ローカルのフィールドは置き換え、ローカルの`_prepend` / `_append`は前後に追加）。

> [!IMPORTANT]
> 以前のバージョンは上記の位置にあるこれらのフィールドを解析はするものの無視していました。当時に信頼登録した設定ファイルはそのまま動作しますが、新たに有効化された位置を実際に使っている場合は、内容を確認したうえで一度`vibe trust`を実行するよう求められます。

**例:**

```toml
# .vibe.toml（共有）
[hooks]
post_start = ["npm install", "npm run build"]

# .vibe.local.toml（ローカル）
[hooks]
post_start_prepend = ["echo 'ローカルセットアップ'"]
post_start_append = ["npm run dev"]

# 結果: ["echo 'ローカルセットアップ'", "npm install", "npm run build", "npm run dev"]
```

### 利用可能なフック

| フック       | 実行タイミング                           | 利用可能な環境変数                       |
| ------------ | ---------------------------------------- | ---------------------------------------- |
| `pre_start`  | worktree作成後、コピー前                 | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |
| `post_start` | コピー後                                 | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |
| `pre_clean`  | worktree削除前（現在のworktreeで実行）   | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |
| `post_clean` | worktree削除後（メインリポジトリで実行） | `VIBE_WORKTREE_PATH`, `VIBE_ORIGIN_PATH` |

**注意**: `post_clean`フックは削除コマンドに`&&`で連結され、`git worktree remove`コマンド完了後にメインリポジトリディレクトリで実行されます。

### フック実行時の出力動作

Vibeはフック実行中にタスクの状態を表示するリアルタイム進捗ツリーを表示します。フックの出力は状況に応じて以下のように処理されます：

- **進捗表示が有効な場合**: フックの標準出力は抑制され、進捗ツリーのみが表示されます。これにより視覚的に見やすくなります。
- **進捗表示が無効な場合**: フックの標準出力は標準エラー出力に書き込まれます（シェルラッパーの`eval`との干渉を避けるため）。
- **失敗したフック**: 進捗表示の有無にかかわらず、常に標準エラー出力が表示されます。これはデバッグを支援するためです。

進捗表示の例：

```
✶ Setting up worktree feature/new-ui…
┗ ☒ Pre-start hooks
   ┗ ☒ npm install
     ☒ cargo build --release
  ⠋ Copying files
   ┗ ⠋ .env.local
     ⠋ node_modules/
```

マーカーの意味：

| マーカー | 意味                                               |
| -------- | -------------------------------------------------- |
| `⠋`      | 待機中または実行中（開始するとスピナーが回ります） |
| `☒`      | 正常に完了                                         |
| `✗`      | 失敗（赤）。理由が `(failed: …)` として続きます    |
| `⊘`      | 中断（淡色）。実行終了時点で未完了のまま           |

フェーズ行（外側の `┗`）自体は結果を持たず、配下のタスクを集約して表示します。未完了のタスクが1つでもあれば `⊘`、そうでなく失敗したタスクがあれば `✗` と `(failed: N task(s) failed)`、いずれでもなければ `☒` になります。

**注意**: 進捗表示は非TTY環境（CI/CDなど）では自動的に無効になり、フックの出力が通常通り表示されます。

### 環境変数

すべてのフックコマンド内で以下の環境変数が使えます：

| 変数名               | 説明                         |
| -------------------- | ---------------------------- |
| `VIBE_WORKTREE_PATH` | 作成されたworktreeの絶対パス |
| `VIBE_ORIGIN_PATH`   | 元リポジトリの絶対パス       |

## セキュリティ

Vibe は CLI ツールのセキュリティベストプラクティスに従っています：

- **シェルインジェクション防止**: シェルラッパーが `eval` する `cd` 行はシングルクォートでエスケープされ（`rust/crates/vibe-shell/src/shell.rs`）、細工されたディレクトリ名によるコマンドインジェクションを防止。プロトコルの全体像は [The stdout Eval Contract](docs/specifications/eval-contract.ja.md) を参照
- **シェル文字列実行の排除**: サブプロセスはシェル文字列ではなく `std::process::Command` に引数配列を渡して起動するため、引数がシェルで解釈されることはない
- **設定ファイルの信頼メカニズム**: `.vibe.toml` と `.vibe.local.toml` の SHA-256 ハッシュ検証
- **パスバリデーション**: ユーザー入力のパスはすべて使用前に検証

詳細なセキュリティチェックリストは [docs/SECURITY_CHECKLIST.ja.md](docs/SECURITY_CHECKLIST.ja.md) を参照してください。

## 開発への参加

開発環境のセットアップとガイドラインについては [CONTRIBUTING.md](CONTRIBUTING.md) を参照してください。

## ライセンス

MIT — [LICENSE](./LICENSE) を参照してください。

v2.x までのリリースは Apache-2.0 で公開されています。MIT ライセンスは v3.0.0 以降に適用されます（[#553](https://github.com/kexi/vibe/issues/553) 参照）。
