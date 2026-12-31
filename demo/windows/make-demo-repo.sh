#!/bin/bash
# 在 Windows（Git Bash）里造一个演示仓库，供 gitg.exe 打开试看。
# 与 demo/repos/*.sh 的区别：临时目录用 $TMPDIR / %TEMP%，不用 /tmp；
# 不依赖 setsid / ss / iconv 这些 Linux 工具。
set -e
DEMO="${1:-${TMPDIR:-${TEMP:-$HOME}}/gitg-demo}"
rm -rf "$DEMO"
mkdir -p "$DEMO" && cd "$DEMO"
git init -q -b main
git config user.name demo
git config user.email demo@example.com
printf '# Demo\n' > README.md
mkdir -p src
printf 'fn main() {}\n' > src/main.rs
git add -A && git commit -qm "feat: 初始化演示仓库"
printf 'fn main() {\n    println!("v2");\n}\n' > src/main.rs
printf 'unused\n' > src/extra.rs
git add src/main.rs && git commit -qm "feat: 打印版本"
printf 'fn main() {\n    println!("v3");\n}\n' > src/main.rs
git commit -qam "fix: 改回 v3"
printf 'staged\n' > src/staged.rs && git add src/staged.rs
printf 'dirty\n' >> src/extra.rs
# 给 Windows 程序用的路径要转成 C:\... 形式，`/tmp/...` 传给 gitg.exe 它不认。
if command -v cygpath >/dev/null 2>&1; then
  WINPATH=$(cygpath -w "$DEMO")
else
  WINPATH="$DEMO"
fi
echo "DEMO_REPO=$DEMO"
echo "DEMO_REPO_WIN=$WINPATH"
echo "打开方式：gitg.exe \"$WINPATH\""
