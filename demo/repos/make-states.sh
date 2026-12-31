#!/bin/bash
# 生成 GitG 视觉验收用的演示仓库（在 WSL 里运行）
set -e
B=/tmp/gitg-demos
rm -rf $B && mkdir -p $B
mk() { d=$B/$1; mkdir -p $d; cd $d; git init -q -b main; git config user.name pbw; git config user.email pbw@example.com; }
commit() { git add -A; git commit -qm "$1"; }

# 01-dirty：同一文件双段（已暂存 + 未暂存）+ 已暂存重命名 + 未跟踪
mk 01-dirty; mkdir -p src/ui
printf 'fn main() {\n    println!("hello");\n}\n' > src/main.rs
printf 'pub fn sidebar() {}\n' > src/ui/sidebar.rs
printf 'pub fn graph() {}\n' > src/ui/graph.rs
commit "feat: 初始提交"
printf 'fn main() {\n    println!("hello, gitg");\n    let x = 1;\n}\n' > src/main.rs
commit "feat: 修改 main 输出"
# main.rs：先暂存一版再改一版 → 同一文件同时出现在已暂存与未暂存两段
printf 'fn main() {\n    println!("hello, gitg");\n    let x = 2;\n}\n' > src/main.rs
git add src/main.rs
printf 'fn main() {\n    println!("hello, gitg");\n    let x = 2;\n    let y = 3;\n}\n' > src/main.rs
printf 'pub fn sidebar() { let _ = 1; }\n' > src/ui/sidebar.rs
git add src/ui/sidebar.rs
git mv src/ui/graph.rs src/ui/graph_view.rs
printf 'notes\n' > notes.txt

# 02-clean
mk 02-clean
printf '# demo\n' > README.md; commit "docs: 初始化"
printf 'hello\nworld\n' > a.txt; commit "feat: 添加 a.txt"

# 03-conflict：合并冲突中
mk 03-conflict
printf 'line1\nvalue = 1\nline3\n' > app.txt; commit "feat: 初始"
git checkout -qb feat
printf 'line1\nvalue = 2\nline3\n' > app.txt; commit "feat: feat 修改 value=2"
git checkout -q main
printf 'line1\nvalue = 3\nline3\n' > app.txt; commit "feat: main 修改 value=3"
git merge feat -m "merge feat" >/dev/null 2>&1 || true

# 04-empty：空仓库 + 未跟踪文件
mk 04-empty
printf 'draft\n' > draft.txt

# 05-diverge：有 upstream，本地领先 2
mk 05-diverge
printf 'v1\n' > f.txt; commit "feat: v1"
git init -q --bare $B/05-remote.git
git remote add origin $B/05-remote.git
git push -q -u origin main
printf 'v2\n' > f.txt; commit "feat: v2"
printf 'v3\n' > f.txt; commit "feat: v3"

ls -1 $B
echo "=== demo repos ready in $B ==="
echo "01-dirty   同一文件双段(main.rs 已暂存 M + 未暂存 M) + sidebar.rs 已暂存 + 重命名 + 未跟踪"
echo "02-clean   干净工作区（2 提交）"
echo "03-conflict 合并冲突中（冲突段 1）"
echo "04-empty   空仓库（无提交，1 未跟踪）"
echo "05-diverge 有 upstream，↑2 ↓0"
