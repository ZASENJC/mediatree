# 外部客户端

## 用 IINA、mpv 或 VLC 播放

打开影片，在播放器下方点：

- **IINA** 或 **MPV**：直接用这个播放器打开。需要这台设备已经装好它，并且支持从网页打开。
- **复制链接**：复制播放地址，粘贴到 VLC 或其他播放器的“打开网络串流”里。

影片有外挂字幕时，复制到的是一个播放列表，播放器会同时载入字幕。

链接里带有临时的访问凭证，6 小时内有效。过期后回到网页重新复制。把链接发给别人，对方在有效期内也能播放。

在外部播放器里看到哪里，不会记录到 MediaTree。

### 一直能用的地址

需要长期使用的地址时，把账号和密码写在地址里：

```text
http://用户名:密码@你的地址:27580/api/stream/影片编号
```

影片编号是影片页面网址末尾的数字。密码会以明文留在播放器的历史记录里，不要在公用设备上这样做。

### 链接打不开

- 播放器所在的设备要能访问 MediaTree。链接里是 `localhost` 时，在别的设备上打不开，请先用机器的地址打开网页，再复制。
- 在 HTTPS 反向代理后面，播放列表里的地址却是 `http://` 时，请设置 [`TRUSTED_PROXIES`](/guide/configuration#放在反向代理后面)。

## Android 客户端

安装独立的 Android 客户端 [ZASENJC/mediatree-app](https://github.com/ZASENJC/mediatree-app)，填写 MediaTree 的地址，例如：

```text
http://192.168.1.10:27580
```

它也可以直接连接 Jellyfin、Emby、SMB 和 WebDAV。

从外网访问时，请先配置好 HTTPS 反向代理和强密码。

## Jellyfin 和 Emby 的客户端

不能连接 MediaTree。MediaTree 没有实现 Jellyfin 或 Emby 的接口。
