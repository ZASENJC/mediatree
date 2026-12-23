# mt-auth

由任务卡 **C7** 实现。token signing/verification, PBKDF2 storage format, download tokens.

行为来自 [05-data-compat.md](../../../docs/rust-refactor/05-data-compat.md) 第 2 节与
[specs/auth-gateway.md](../../../docs/rust-refactor/specs/auth-gateway.md)（B8 产出），
`09-diff-registry.md` 的 DIFF-003 / DIFF-004 在本 crate 落地。

所有者车道见 `docs/rust-refactor/07-workstreams.md` 第 1 节；成员列表见
`rust/Cargo.toml` 的注释。`cargo xtask check-owners` 会检查本 README 仍然存在。

## 模块

| 模块 | 内容 | Python 来源 |
|---|---|---|
| `token` | `kind:expiry:nonce:hexsig` 的签发与 6 步校验；`TokenSigner` 带 DIFF-004 闸门；`token_nonce` 取熵失败时返回错误，调用方必须拒绝签发 | `security.py:62-82` |
| `internal` | 平台内部令牌 `T(P,g)`（CCR-009 §1）、`RootKey`、任意长度密钥的 HMAC 构造 | — |
| `password` | `pbkdf2:salt16B:key32B`、sha256 × 100000、旧 sha256 透明升级 | `database.py:728-760`、`auth.py:13-35` |
| `pyint` | CPython `int(str)` 的完整语法（`+42` / ` 42 ` / `1_000` / Unicode 数字） | — |
| `pyhex` | CPython `bytes.fromhex()`（允许 ASCII 空白、大小写不敏感）与 `bytes.hex()` | — |

## 为什么自带 `pyint` / `pyhex`

token 校验的第 5 步是 `int(expiry_raw)`，第 7 步是**用解析后的整数**重新签名
（`security.py:62-65` 的 f-string 画的是 `int`，不是字面量）。两者合起来的可观察后果：
`media:+1704088800:<对 1704088800 的签名>` **通过**，而 `<对 "+1704088800" 的签名>` **不通过**
（金标 `media.expiry-plus-sign`）。`i64::from_str` 与 CPython `int()` 的可接受集合不同
（前导尾随空白、下划线、Unicode 数字），差异会直接变成 401 或误放行，
所以语法按 CPython 实测实现并由测试钉住。

`bytes.fromhex` 允许字节对之间的 ASCII 空白、且**大小写不敏感**；
token 签名比较则**大小写敏感**。这两条规则相邻而且相反，是本节最容易混淆的地方，
两边各有金标行（`legacy sha256 wrong`、`media.sig-uppercase-hex`）。

## 不做什么

- 不含 HTTP：`X-MT-Auth` 的判定在网关（C5），本 crate 只提供原语。
- 不读配置文件：`secret` 与 `configured` 由调用方传入，避免共享库持有全局状态（红线 4）。
- 不实现 `download:` token：五段格式与单次消费都在网关（DIFF-003）。
