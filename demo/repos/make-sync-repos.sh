#!/bin/bash
# 同步五态演示仓库：07-rejected（推送被拒）、08-firstpush（首次推送设上游）
set -e
B=/tmp/gitg-demos
rm -rf $B/07-rejected $B/07-seed $B/07-remote.git
git init -q --bare -b main $B/07-remote.git
mkdir -p $B/07-seed; cd $B/07-seed; git init -q -b main
git config user.name pbw; git config user.email pbw@example.com
printf 'v1\n' > f.txt; git add -A; git commit -qm "feat: v1"
git remote add origin $B/07-remote.git; git push -q -u origin main
git clone -q $B/07-remote.git $B/07-rejected
cd $B/07-rejected; git config user.name pbw; git config user.email pbw@example.com
cd $B/07-seed; printf 'v2 remote\n' > f.txt; git add -A; git commit -qm "feat: 远端新提交"; git push -q origin main
cd $B/07-rejected; printf 'v3 local\n' > f.txt; git add -A; git commit -qm "feat: 本地新提交"
git -C $B/07-rejected status -sb | head -1
git -C $B/07-rejected log --oneline -2

rm -rf $B/08-firstpush $B/08-remote.git
git init -q --bare -b main $B/08-remote.git
mkdir -p $B/08-firstpush; cd $B/08-firstpush; git init -q -b main
git config user.name pbw; git config user.email pbw@example.com
printf 'hello\n' > README.md; git add -A; git commit -qm "docs: 初始化"
git remote add origin $B/08-remote.git
echo "08-firstpush ready"
