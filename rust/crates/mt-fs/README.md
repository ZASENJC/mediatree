# mt-fs

限定根目录的读写、原子写入、归档解包。模块访问媒体库、封面、备份等路径都经过这里。

## 选哪个入口

| 场景 | 用法 |
|---|---|
| 播放、探测扫描登记过的媒体文件 | `root.open_library_file(path)` |
| 数据库里保存的封面、剧照绝对路径（Python `_safe_local_file`） | `root.resolve_path(path)?.open()`，多个根依次尝试 |
| 请求里的相对路径（`/api/media/{path}`、静态文件） | `root.resolve_existing(relative)?.open()` |
| 写文件 | `write_atomic(&root.resolve_for_create(relative)?, bytes)`；流式用 `write_atomic_with(target, mode, …)` |
| 上级目录可能不存在 | 先 `.create_parent()?`；建目录用 `.create_dir_all()` |
| 解包 | `extract_file(path, root, limits)`；已打开并校验过摘要的文件用 `extract_archive(&mut file, …)` |
| 解用户上传的 zip | `extract_zip(&mut source, root, limits)` |

`Contained::as_path()` 只用于日志，或传给 ffmpeg 这类只接受路径的程序。

## 符号链接

- 一般路径：链接可以指向根内任何位置（绝对或相对），指向根外则拒绝，与 Python 的 `resolve()` 加 `is_relative_to()` 相同。
- `open_library_file` 例外：路径字面上在根内即可，链接可以指向其他磁盘。Python 会扫描并播放这样的链接，不能让用户升级后放不了。
- 根目录自身可以是链接。

## 约束

- `Contained` 持有解析时打开的上级目录，读写都相对这个句柄并带 `O_NOFOLLOW`。解析之后目录或文件被换成链接，不会影响根外的内容。
  它应随用随建，不要长期保存；`Root` 可以长期保存。
- 写入总是先写同目录的临时文件再改名，不改动原 inode，其他硬链接保持原样。新文件默认 `0600`，已有文件保留权限。
  改名后目录同步失败会返回错误，此时内容已经替换。
- 解包先完整检查一遍再写入，两遍内容不一致即报错。大小按实际写出的字节计算，解析器读入内存的元数据每个成员不超过 1 MiB。
  出错时目标目录可能留有部分文件，所以要解到临时目录，成功后再改名启用。
- 归档里的链接和设备一律拒绝。权限只区分 `0755` 与 `0644`。
- zip 只认存储和 deflate。名字含反斜杠、空段、`.`，两个成员同名或只差大小写，中央目录与成员自己的头部不一致，
  有成员没登记进中央目录，以及加密，都拒绝。中央目录最多读 1 MiB 加每个成员 4 KiB。
