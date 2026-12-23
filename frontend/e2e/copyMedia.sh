#!/bin/sh
# 复制样本媒体库，另加一个没有按文件夹整理的库。用法：copyMedia.sh <仓库根目录> <目标目录>
set -eu
cp -r "$1/fixtures/media" "$2"
video="$1/fixtures/media/Edge Cases/单视频目录/单视频.mkv"
mkdir -p "$2/平铺电影/电影合集"
for name in '千与千寻 (2001)' '沙丘2 (2024)'; do
  cp "$video" "$2/平铺电影/电影合集/$name.mkv"
done
cp "$video" "$2/平铺电影/沙丘 (2021).mkv"
cp "$video" "$2/平铺电影/攻壳机动队 (1995).mkv"
