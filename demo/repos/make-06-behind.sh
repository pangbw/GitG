#!/bin/bash
# 06-behind：本地落后上游 2 个提交（可拉取横幅）
set -e
D=/tmp/gitg-demos/06-behind
rm -rf $D /tmp/gitg-demos/06-remote.git && mkdir -p /tmp/gitg-demos/06-remote.git
git init -q --bare /tmp/gitg-demos/06-remote.git
git -C /tmp/gitg-demos/06-remote.git config receive.denyCurrentBranch ignore
mkdir -p $D && cd $D
git init -q -b main
git config user.name pbw; git config user.email pbw@example.com
printf 'v1\n' > app.txt; git add -A; git commit -qm "feat: v1"
git remote add origin /tmp/gitg-demos/06-remote.git
git push -q origin main
git branch --set-upstream-to=origin/main main >/dev/null
printf 'v2\n' >> app.txt; git commit -qam "feat: v2"
git push -q origin main
printf 'v3\n' >> app.txt; git commit -qam "feat: v3"
git push -q origin main
# 本地退回第一个提交，制造落后 2 个提交的状态
git checkout -q $(git rev-list --max-parents=0 HEAD) 2>/dev/null || true
git reset -q --hard $(git rev-list --max-parents=0 HEAD)
git branch -q --set-upstream-to=origin/main main
echo "ahead/behind: $(git rev-list --left-right --count origin/main...main)"
