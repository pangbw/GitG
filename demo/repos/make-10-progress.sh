#!/bin/bash
# 多对象 + 大总量：让 transfer_progress 的「接收对象 x/y」有几百个步进
set -e
B=/tmp/gitg-net
rm -rf /tmp/gitg-big-src && mkdir -p /tmp/gitg-big-src && cd /tmp/gitg-big-src
git init -q -b main
git config user.name pbw; git config user.email pbw@example.com
git config core.compression 0
mkdir -p data
python3 - <<'PY'
import random
random.seed(11)
for i in range(400):
    with open(f'/tmp/gitg-big-src/data/f{i:04d}.bin','wb') as f:
        f.write(bytes(random.getrandbits(8) for _ in range(300_000)))
PY
git add -A && git commit -qm "feat: 400 个高熵文件（约 120MB）"
rm -rf $B/big.git && git init -q --bare $B/big.git
git -C $B/big.git config core.compression 0
git push -q $B/big.git main
git -C $B/big.git count-objects -vH | grep -E "size-pack|count"
du -sh /tmp/gitg-net/big.git
rm -rf /tmp/gitg-demos/10-progress && mkdir -p /tmp/gitg-demos/10-progress
cd /tmp/gitg-demos/10-progress
git init -q -b main
git config user.name pbw; git config user.email pbw@example.com
printf 'x\n' > a.txt; git add -A; git commit -qm "feat: init"
git remote add origin git://127.0.0.1:19418/big.git
echo "remote: $(git remote get-url origin)"
