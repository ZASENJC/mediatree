更新包的签名公钥放在这里，文件名 `<密钥名>.pub`，由 `cargo xtask keygen` 生成。
构建镜像时整个目录复制到 `/opt/mediatree/keys/`。私钥不得入库。

目录里没有公钥时，更新器只校验 sha256。
