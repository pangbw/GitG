#!/bin/bash
# X11 后端启动 GitG（WSLg 的 Wayland 2× 问题绕行）；默认按预览客户区 1100×720 加装饰补偿的 --size 1138x779
unset WAYLAND_DISPLAY
export DISPLAY=:0 WINIT_X11_SCALE_FACTOR=1
cd /home/pbw/Github/GitG
has_size=0
for a in "$@"; do case "$a" in --size|--size=*) has_size=1;; esac; done
extra=()
if [ "$has_size" = "0" ]; then extra=(--size 1138x779); fi
: > /tmp/gitg-app.log
exec ./target/debug/gitg "${extra[@]}" "$@" >> /tmp/gitg-app.log 2>&1
