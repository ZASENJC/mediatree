# Spec B9 · 更新器与交付

- 规格探索者：B9（spec-explorer，独立 agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（版本 `1.1.01`）
- 对应实现卡：E16（updater，拆 E16a 版本与基线 / E16b 应用包 / E16c Docker 回放）、C4c（host 提供 `/api/version`）、C8（热替换暂存与激活）、G2（host 担任 entrypoint 的应用包选择）、G3（应用包签名与发布）
- 金标：`tools/golden/updater_delivery.py` → `fixtures/golden/updater_delivery/`（17 个文件，552 KB）
- 状态：**已定稿，待 E16 实现者与契约负责人评审**；本文所有 DIFF 引用均为**已批准**条目（DIFF-015、DIFF-053），本文不自行批准任何新 DIFF

> 本卡是风险最高的模块（`07-workstreams.md` §4 关键路径 `B9 → E16`）。原因不是逻辑复杂，而是**它要重建用户的生产容器**：`_inspect_container_config()` 漏一个字段、`_build_docker_run_script()` 错一个引号，用户看到的是"数据全丢"或"密码变成 `***`"。因此本文的证据密度和 §4/§5 的字节级金标要求高于其他 B 卡。

---

## 0. 六个关键问题的结论（先给答案）

### Q1 · 版本基线的比较规则

**一个版本基线，两个"层面"（应用包 overlay / 镜像内置 base），有效版本取二者较高的一个。**

精确公式（`updater.py:216-255`）：

```
runtime_version  = get_current_version()          # APP_DIR/VERSION → VERSION_FILE → BASE_APP_DIR/VERSION → "unknown"
base_version     = get_base_version()             # BASE_APP_DIR/VERSION → VERSION_FILE → "unknown"
current_source   = get_current_source()           # "base" | "app-package" | "docker-image"
overlay_active   = (current_source == "app-package")

effective_version = runtime_version
if norm(base_version) > norm(effective_version):  # 严格大于
    effective_version = base_version

overlay_is_outdated = overlay_active and norm(base_version) > norm(runtime_version)
```

`norm(v)` 即 `_normalize_version()`（`updater.py:258-266`）：

```
strip() → lstrip("vV") → split("-")[0] → 按 "." 切分取前 3 段 → tuple(int(p) ...)
任何异常 → (0, 0, 0)
```

- **关键语义（必须逐字复现）**：取前 3 段，所以 `1.2.3.4` 与 `1.2.3` 相等；`1.1` 与 `1.1.0` **不相等**（`(1,1) < (1,1,0)`，长度不同）；`unknown`/`1.2.x` 一律得到 `(0,0,0)`，而 `(0,0,0)` 是"无法解析"的哨兵，不是"版本 0"。
- **三处调用点用的都是这个 `norm`**：
  1. `get_version_state()` 取 `base` 与 `runtime` 较高者（`updater.py:223`）；
  2. `get_available_versions()` 用 `effective_version` 判断 `has_update = any(norm(release) > norm(effective))`（`updater.py:953-954`）；
  3. `mark_update_success_after_restart()` 用 `effective` 与目标 tag 比较，`landed != (0,0,0) and landed < norm(target)` 才算"回滚"（`updater.py:749-769`）。**`(0,0,0)` 不判失败**，理由写在 docstring（`updater.py:751-752`）：VERSION 缺失不等于回滚。

**`status_note` 的四分支**（`updater.py:230-244`，中文文案逐字保留，`06-collaboration.md` 红线 9）：

| 条件 | `status_note` |
|---|---|
| `overlay_is_outdated` | `当前已更新到 {effective}。运行中的应用包仍是 {runtime}，镜像内置版本是 {base}。` |
| overlay 且 `base != "unknown"` 且 `norm(runtime) > norm(base)` | `当前已更新到 {effective}。镜像内置版本为 {base}。` |
| overlay 且 `base != "unknown"` | `当前已更新到 {effective}。` |
| `current_source in {"base","docker-image"}` 且 `effective != "unknown"` | `当前已更新到 {effective}。` |
| 其余 | `""` |

**另一个独立的版本闸门（与上面的基线不是一回事）**：`_apply_image_update_gate()`（`updater.py:913-926`）+ `_find_blocking_image_release()`（`:878-897`）。若存在一个 `requires_image_update` 的 release，其版本落在 `(norm(base_version), norm(target)]` **左开右闭**区间内，则目标应用包被改判为 `docker-image-required`，`reason` 由 `_image_gate_reason()`（`:900-910`）生成中文文案。判据是 **镜像内置版本 `base_version`**，不是 `effective_version`——所以应用包 overlay 再新，也拦不住"必须先更新镜像"。金标 `updater.available_versions.json` 的 `image_gate_blocks` / `image_gate_already_crossed` 两个用例固定这一行为。

---

### Q2 · 应用包流程、`releases/` 布局与回滚

**目录布局**（`05-data-compat.md` §6，实现见 `updater.py:45-48`）：

```
data/
  releases/
    current          # 指针文件：内容是一个版本号 + "\n"
    previous         # 指针文件：版本号，或字面量 "__base__"
    <ver>/           # 解压后的应用包，含 app/main.py, frontend/dist/index.html, VERSION
    <ver>.staging/   # 安装中的临时目录，成功后 rename 成 <ver>
  updates/
    status.json              # 更新状态（唯一的状态真相）
    docker-update.log        # Docker 路径的 helper 日志
    mediatree-app-<ver>.tar.gz
```

**安装流程**（`perform_app_package_update`，`updater.py:1034-1102`）：

| # | 步骤 | 证据 |
|---|---|---|
| 0 | `version.lstrip("vV")`；为空或含 `_FORBIDDEN_CHARS`（`;&\|$\`\\\n\r`）→ `ValueError` | `:1035-1037`、`:63` |
| 1 | `_get_release_entry()` 找不到 → `{"ok": False, "error": "未找到版本 {v} 的 release。"}` | `:1039-1041` |
| 2 | `requires_image_update` → 原样返回 `reason` + `requires_image_update: True` | `:1042-1044` |
| 3 | `base_api > BASE_API_VERSION(1)` → "该应用包需要更新的基础镜像版本，请使用完整镜像更新。" | `:1045-1050` |
| 4 | 无 `archive_url` → "release 中缺少应用包 tar.gz。" | `:1051-1052` |
| 5 | 清空并重建 `<ver>.staging/` | `:1060-1062` |
| 6 | 流式下载 → `updates/mediatree-app-<ver>.tar.gz`，**每 256 KiB 写一次 status.json**（`downloading`） | `:987-1004` |
| 7 | sha256 校验（`manifest.sha256` 优先，否则取 `*.sha256` 文件第一段）；不一致 → "应用包 sha256 校验失败。" | `:1064-1068`、`:977-984` |
| 8 | `_safe_extract_tar()` 解压到 staging | `:1071`、`:1007-1016` |
| 9 | `_is_valid_app_dir(staging)`：`app/main.py` + `frontend/dist/index.html` + `VERSION` 三者皆文件，否则 "应用包结构无效，缺少 app/main.py、frontend/dist/index.html 或 VERSION。" | `:1072-1073`、`:572-577` |
| 10 | staging 内 `VERSION` 与请求版本不一致 → "应用包版本不匹配: {pkg} != {v}" | `:1075-1077` |
| 11 | **换前指针**：若 `current` 有效且 `!= 目标版本` → `previous = current`；否则若 `get_current_source()=="base"` 且当前版本 `!=` 目标 → `previous = "__base__"` | `:1079-1083` |
| 12 | `rm -rf <ver>/` → `staging.rename(<ver>)` → `current = <ver>` | `:1085-1088` |
| 13 | `_request_process_restart()`：写 `restarting` 状态，起线程 1 秒后 `os._exit(0)` | `:1090`、`:1019-1031` |
| 14 | 任何异常 → 删 staging、写 `error` 状态（`message = str(e)`）、`logger.exception`、返回 `{"ok": False, "error": ...}` | `:1097-1102` |

**重启后的标记与清理**（`mark_update_success_after_restart()`，`updater.py:721-786`，由 `main.py:60` 的 lifespan 调用）：

- 只处理 `status == "restarting"` 的状态，其它直接返回（`:741-742`）。
- `update_type == "docker-image"` 且 `target` 非空时做落地校验（见 Q1）；未落地 → `status = "error"`，中文消息 `完整镜像更新未生效，服务仍运行 {effective}。容器已回滚到旧版本，详情见 data/updates/docker-update.log。`，**保留 `logs`**（`:749-768`）。
- 否则写 `success` / `更新已完成。`；`update_type == "app-package"` 时再调 `_cleanup_old_app_packages(get_current_version())`，异常只 warning（`:771-783`）。
- **清理键取 `get_current_version()`（overlay 实际安装的包），不是 effective**，注释明确（`:780-781`）。`_cleanup_old_app_packages`（`:595-634`）保留集合 = `{传入版本, releases/current}` ∪ `{releases/previous}`（仅当 previous 非 `__base__` 且目录有效）；`.staging` 一律删；归档按 `mediatree-app-<ver>.tar.gz` 的版本号判断；两个列表排序后返回。

**回滚**（`rollback_app_package()`，`updater.py:1105-1124`）：

| `previous` | 行为 | 返回 |
|---|---|---|
| `"__base__"` | `previous = current`（记下当前），删除 `releases/current` 指针，重启 | `已回滚到镜像内置版本，服务正在重启...`，`version = base VERSION` |
| 指向有效目录 | `previous = current`；`current = previous`，重启 | `已回滚到 {previous}，服务正在重启...` |
| 无 / 无效目录 | 不动，返回失败 | `没有可回滚的上一版本。` |

- `can_rollback()`（`:645-649`）与 `_get_rollback_version()`（`:652-658`）是**两个独立判断**，都会在 `status.json` 里重新计算（`:689-690`、`:713-714`）。
- **回滚是"交换指针"，不是"删除新版"**：回滚后 `previous` 变成刚才的 `current`，所以再点一次回滚会回到被回滚掉的版本。金标 `app_package.fs_flow.json` 的 `rollback_cases.previous_equals_current` 记录了这一可交换性。

**entrypoint 侧的落地规则**见 Q4。两个角色分工明确：updater 管"指针指向谁"，entrypoint 管"指针指向的目录是否可用、以及镜像内置版本是否更高"。

---

### Q3 · Docker 流程与 `test_docker_update_safety.py` 的逐条映射

**流程**（`perform_docker_update()`，`updater.py:1698-1939`）：

1. 版本校验（同 Q2 第 0 步，`:1713-1716`）→ 写 `installing` / `正在准备完整镜像更新...`
2. `_check_docker_available()`（`:1180-1193`）：`/var/run/docker.sock` 不存在或 `shutil.which("docker")` 为空 → 两段**固定中文提示**，写入 `logs` + `error` 状态并返回 `{"ok": False}`
3. `_get_container_ids()`（`:1196-1237`）：cgroup 正则 `/docker-([0-9a-f]{64})\.scope` 与 `/docker/([0-9a-f]{64})` → 短 id 12 位、全长 id；再 `socket.gethostname()`；最后字面量 `"mediatree"`；去重保序
4. 逐个候选 `_inspect_container_config()`，全部失败 → 英文错误 `Cannot inspect running container. Ensure docker.sock is mounted and the container is running.`（`:1748-1759`）
5. `docker pull zasenjc/mediatree:<tag>`（超时 300 s，逐步写日志）
6. `docker image inspect docker:cli` → 缺则 `docker pull docker:cli`（超时 120 s）
7. `_helper_log_mount(config)` + 两条路径之一：
   - **compose 路径**（`is_compose_managed` 且 `compose_project` 非空）：`_build_compose_yaml()` → 作为 stdin 传给 `docker run --rm ... -i docker:cli sh -c "cat > /tmp/c.yml && docker compose -f /tmp/c.yml --project-name <proj> up -d"`（`:1839-1880`）
   - **run 路径**：`_build_docker_run_cmd()` + `_build_docker_run_script()` → `docker run --rm ... docker:cli sh -c <script>`（`:1881-1909`）
8. 两个 helper 都是 `Popen(..., start_new_session=True)` fire-and-forget；当前进程随后会被自己的容器停掉，所以 helper 的 stdout/stderr 全部 `DEVNULL`，**唯一可诊断的输出是挂载到 `data/updates/docker-update.log` 的那份**。

**`_inspect_container_config()` 捕获的 21 个键**（`updater.py:1266-1288`，金标 `docker.inspect.json → captured_keys`）：

| 键 | 来源 | 缺席时的值 |
|---|---|---|
| `name` | `info.Name.lstrip("/")` | `""` |
| `env` | `Config.Env` | `[]` |
| `port_bindings` | `HostConfig.PortBindings` | `{}` |
| `restart_policy` | `HostConfig.RestartPolicy` | `{}` |
| `binds` | `HostConfig.Binds` | `[]`（**只被采集，从不回放**） |
| `mounts` | `info.Mounts` | `[]` |
| `network_mode` | `HostConfig.NetworkMode` | `""` |
| `privileged` | `HostConfig.Privileged` | `False` |
| `cap_add` | `HostConfig.CapAdd` | `[]` |
| `user` | `Config.User` | `""` |
| `security_opt` | `HostConfig.SecurityOpt` | `[]` |
| `group_add` | `HostConfig.GroupAdd` | `[]` |
| `init` | `bool(HostConfig.Init)` | `False` |
| `stop_timeout` | `Config.StopTimeout` | `0` |
| `log_config` | `HostConfig.LogConfig` | `{}` |
| `devices` | `HostConfig.Devices` | `[]` |
| `extra_hosts` | `HostConfig.ExtraHosts` | `[]` |
| `labels` | `Config.Labels` | `{}` |
| `is_compose_managed` | `bool(labels["com.docker.compose.project"])` | `False` |
| `compose_project` | 同上标签的值 | `""` |
| `compose_service` | `labels["com.docker.compose.service"]` | `""` |

- 返回 `None` 的六种情况：`returncode != 0`、stdout 空、stdout 全空白、非法 JSON、`[]`、`{}`，以及 `TimeoutExpired` / `OSError` 等任何异常（`updater.py:1250-1290` 的 `try/except Exception: return None`）。金标 `docker.inspect.json → failure_modes` 逐条固定。
- 只采 `Config`、`HostConfig`、`Mounts` 三个来源。**注意 `Config.Image`、`Cmd`、`Entrypoint`、`Volumes`、`Ulimits`、`Sysctls`、`Resources`（CPU/内存限制）、`Dns`、`Links`、`ReadonlyRootfs`、`Tmpfs`、`PidMode`、`IpcMode`、`UsernsMode`、`Platform` 都没有被采集，也不会被回放**——见 §6 D-01。

**`_build_compose_yaml()` 的生成规则**（`updater.py:1335-1478`，逐行见 §4.3）：`services:` → 服务名（`compose_service or name or "mediatree"`，**不加引号**）→ `image: zasenjc/mediatree:<tag>` → `container_name`（双引号）→ `restart`（双引号）→ `ports` → `volumes` → `environment` → `network_mode` → `privileged` → `cap_add` → `user` → `group_add` → `security_opt` → `init` → `stop_grace_period` → `devices` → `extra_hosts` → `logging` → 空行 + 顶层 `volumes:`（每个具名卷 `external: true`）。所有值经 `_yaml_dq()`（只转义 `\` 和 `"`，`:1330-1332`）。

**`_build_docker_run_script()` 的 rename 交换逻辑**（`updater.py:1623-1695`，金标 `docker.run_script.json` 逐场景整段文本）：

```
set -u; <日志重定向片段>
echo "[$(date -u ...)] starting container swap";
rollback() { if [ "$had_prev" = 1 ]; then docker rm -f NAME; docker rename PREV NAME && docker start NAME;
             echo 'rollback finished'; else echo 'no rollback container; service is down'; fi; };
docker rm -f PREV >/dev/null 2>&1;        # 清掉上一次尝试残留的 rollback 容器
had_prev=0;
if docker rename NAME PREV; then had_prev=1; docker stop PREV >/dev/null 2>&1;
else echo 'rename failed; no rollback container available'; fi;
if <真实 docker run 命令>; then
    echo 'new container created; watching it for 15s'; alive=0; waited=0;
    while [ "$waited" -lt 15 ]; do sleep 1; waited=$((waited+1));
        state=$(docker inspect -f '{{.State.Running}}' NAME 2>/dev/null);
        restarts=$(docker inspect -f '{{.RestartCount}}' NAME 2>/dev/null);
        [ "$state" != 'true' ]    && { alive=0; echo "new container stopped after ${waited}s (running=$state)"; break; }
        [ "$restarts" != '0' ]    && { alive=0; echo "new container is restart-looping after ${waited}s (restarts=$restarts)"; break; }
        alive=1;
    done;
    if [ "$alive" = 1 ]; then
        echo 'new container stayed up; discarding rollback container';
        if [ "$had_prev" = 1 ]; then docker rm -f PREV >/dev/null 2>&1; fi;
    else echo 'new container did not stay up; rolling back'; rollback; fi;
else echo 'new container failed to start; rolling back'; rollback; fi
```

四个 load-bearing 细节（每一条都有独立金标）：

1. **先 rename 再 run**：旧容器在全过程中都存在，失败可回滚（金标 `docker.run_script.json → statement_order`：`docker rename` 的 index 必须小于 `docker run -d` 的 index）。
2. **`had_prev` 用 `if ... then had_prev=1`，不是 `docker rename ... && had_prev=1`**：`&&` 在 `set -u` 下不改变退出码语义，但把赋值和重命名绑在同一命令链上后，脚本后续的 `if [ "$alive" = 1 ]` 成功分支会因链尾状态影响整体退出码；更直接的原因是要在 rename 失败时仍**继续**执行 run（否则重命名失败就等于放弃更新）。实测 `rename_fails_no_rollback_container` 场景：脚本退出码 0，输出 `rename failed; no rollback container available` + `new container stayed up`。
3. **成功路径用 `if [ "$had_prev" = 1 ]; then ... fi`，不是 `&&`**：保证成功更新后脚本整体 `exit 0`（金标 `docker.shell_behaviour.json → scenarios[*].outcome.returncode == 0`，6 个场景全部为 0）。
4. **`rm -f PREV` 只出现在两处**：开头清残留（在任何 `inspect` 之前）和**settle 窗口通过之后**（金标 `rm_prev_after_first_inspect = true`）。`docker run -d` 返回 0 只代表"创建并启动"，不代表"能活下来"，15 秒观察窗口就是为此存在（`updater.py:55-60`）。

**`test_docker_update_safety.py` 的全部 23 个用例逐条映射**（金标 `validation.test_mapping.json` 由 AST 交叉校验，用例数与映射数不等即生成失败）：

| # | 测试（类.方法） | 钉住的规则 | 本文位置 | 实现位置 |
|---|---|---|---|---|
| 1 | `InspectContainerConfigTest.test_captures_runtime_hardening_and_named_volume` | 21 个键全部采集，含 `user`/`security_opt`/`group_add`/`init`/`stop_timeout`/`log_config`/`devices`/`extra_hosts`，且 `mounts` 里保留 `Type=volume` | §4.2、RULE-INSPECT-1..9 | `updater.py:1266-1288` |
| 2 | `DockerRunCommandTest.test_named_volume_is_preserved` | 具名卷按**卷名**回放（`mediatree_data:/app/data:z`），bind 按**源路径**回放（`:ro` 后缀） | §4.4、RULE-MOUNT-2 | `:1293-1312`、`:1315-1319`、`:1514-1516` |
| 3 | `DockerRunCommandTest.test_runtime_hardening_flags_are_replayed` | `--user` / `--security-opt` / `--group-add` / `--init` / `--stop-timeout` / `--log-opt` / `--device` / `--add-host` 八个开关 | §4.4、RULE-RUN-2 | `:1537-1574` |
| 4 | `DockerRunCommandTest.test_real_env_values_are_kept_in_the_command` | `docker run` 的 `-e` 是**真实值** | §5.3、SEC-1 | `:1518-1522` |
| 5 | `DockerRunScriptTest.test_script_executes_real_secret_values_not_redacted_placeholders` | 脚本里是真实值，且**不含** `AUTH_PASS=***` | §5.3、SEC-1 | `:1645` |
| 6 | `DockerRunScriptTest.test_script_keeps_previous_container_for_rollback` | rename→run 顺序；有 `docker rename PREV NAME` + `docker start NAME`；不得有 `docker rm -f NAME;` | §4.5、RULE-SWAP-1..3 | `:1661-1695` |
| 7 | `DockerRunScriptTest.test_log_redaction_is_still_applied_to_log_output_only` | `_format_command_for_logs()` 仍然把值打成 `***`（仅日志） | §5.4、SEC-2 | `:111-113`、`:104-108` |
| 8 | `HelperLogMountTest.test_named_data_volume_is_mounted_into_helper` | 数据目录是具名卷时，helper 拿到 `-v mediatree_data:/out` | §4.6、RULE-HELPER-1 | `:1586-1597` |
| 9 | `HelperLogMountTest.test_bind_mounted_data_dir_is_mounted_into_helper` | 数据目录是 bind 时同理 | §4.6、RULE-HELPER-1 | 同上 |
| 10 | `HelperLogMountTest.test_missing_data_mount_yields_no_helper_mount` | 没有匹配的挂载 → `[]`（此时 helper 输出到 DEVNULL） | §4.6、RULE-HELPER-2 | 同上 |
| 11 | `ComposeYamlTest.test_named_volume_is_declared_as_external` | `volumes:` 顶层块 + `external: true` | §4.3、RULE-COMPOSE-6 | `:1467-1476` |
| 12 | `ComposeYamlTest.test_runtime_hardening_is_preserved` | compose 里 `user`/`security_opt`/`init`/`stop_grace_period`/`group_add`/`extra_hosts` 都在 | §4.3、RULE-COMPOSE-4 | `:1408-1453` |
| 13 | `LogRedirectSnippetTest.test_unwritable_log_still_runs_the_container_swap` | 日志目录不可写时脚本**不中止**，swap 仍执行 | §4.7、RULE-LOG-2 | `:1600-1620` |
| 14 | `LogRedirectSnippetTest.test_writable_log_captures_output_instead_of_stdout` | 可写时输出重定向进 `docker-update.log`，stdout 为空 | §4.7、RULE-LOG-1 | 同上 |
| 15 | `LogRedirectSnippetTest.test_snippet_does_not_use_a_special_builtin_to_probe` | 片段的探针既不是 `exec ... \|\| ...` 也不是 `: >>LOG` | §4.7、RULE-LOG-2 | 同上 |
| 16 | `ContainerSettleTest.test_healthy_container_discards_the_rollback_container` | settle 通过 → 才删 PREV | §4.5、RULE-SWAP-4 | `:1685-1687` |
| 17 | `ContainerSettleTest.test_container_that_dies_after_start_is_rolled_back` | 新容器中途 `Running=false` → 回滚 | §4.5、RULE-SWAP-5 | `:1679-1690` |
| 18 | `ContainerSettleTest.test_restart_looping_container_is_rolled_back` | `RestartCount != 0` → 回滚 | §4.5、RULE-SWAP-6 | `:1681-1682` |
| 19 | `ContainerSettleTest.test_rollback_container_is_not_destroyed_before_the_settle_window` | 删除 PREV 的最后一次必须晚于第一次 inspect | §4.5、RULE-SWAP-4 | `:1667`、`:1687` |
| 20 | `HelperCommandLoggingTest.test_password_containing_a_space_is_not_persisted` | 含空格的密码不得进日志 | §5.4、SEC-3 | `:115-133` |
| 21 | `HelperCommandLoggingTest.test_password_starting_with_a_delimiter_is_not_persisted` | 以 `;` 开头的密码不得进日志 | §5.4、SEC-3 | 同上 |
| 22 | `HelperCommandLoggingTest.test_simple_password_is_not_persisted` | 普通密码不得进日志 | §5.4、SEC-3 | 同上 |
| 23 | `HelperCommandLoggingTest.test_helper_invocation_stays_identifiable` | 替换后仍是可读的 `docker run --rm ... docker:cli sh -c '<helper script>'` | §5.4、SEC-4 | `:131-133` |

**覆盖结论：23/23 全覆盖，无遗漏、无多余。** 金标脚本用 AST 枚举该文件的全部 `test_*`，缺映射或映射到不存在的用例都会 `SystemExit`。

---

### Q4 · 应用包选择规则（`docker/entrypoint.sh` 的 `valid_app_dir()`）

`valid_app_dir()`（`docker/entrypoint.sh:19-22`）判定**三个文件同时是普通文件**：`app/main.py`、`frontend/dist/index.html`、`VERSION`。**任何一个缺失即视为无效包**——这正是 `05-data-compat.md` §7 里"Rust 应用包没有 `app/main.py`，旧 entrypoint 会判定它无效"的机制来源。

`choose_app_dir()`（`:49-77`）的完整判定树：

| 顺序 | 条件 | 结果 |
|---|---|---|
| 1 | `releases/current` 存在、`valid_app_dir(releases/current)` 为真 | 取该目录 |
| 1a | 且 `base_version` 与 `current_version` 都非空且 `version_gt(base, current)` | **改用 `BASE_DIR`**（镜像内置版本更高时优先镜像） |
| 2 | 否则 `releases/previous` 存在且有效 | 取该目录，**并把 `current` 指针改写为 `previous`**（`:71`） |
| 2a | 且 `version_gt(base, previous)` | 改用 `BASE_DIR` |
| 3 | 其余 | `BASE_DIR`（镜像内置） |

- `current` 指针存在但目录无效（如半解压、被删）时会**静默跳到 `previous`**，这是唯一的自动降级路径。
- 进程崩溃恢复（`:129-139`）：`app-package` 退出码非 0 时，若 `previous` 与 `current` 不同且有效 → `current = previous` 继续循环；否则删掉 `current` 指针回到镜像内置版本。退出码 0 视为"正常重启"，直接重进循环。
- `version_weight()`（`:31-43`）用 `printf '%d%03d%03d'` 拼出 `major*1e6 + minor*1e3 + patch`。**它把 `08`/`09` 当八进制**，见 §6 D-02。
- 该脚本的行为无法在 Python 里直接执行（需要完整目录树），因此金标用**逐行翻译的 Python 复刻**（`tools/golden/updater_delivery.py:_choose_app_dir`）固定 11 个布局用例 + 14 个 `version_weight` 输入 + 6 组比较。复刻与 shell 的差异点在 §6 D-02 明确登记。

---

### Q5 · `/api/version` 的响应结构（DIFF-015）

`routers/update.py:15-28` 原样透传 `get_version_state()` 的 8 个键，**顺序即插入顺序**（FastAPI 按 dict 顺序序列化）：

```json
{
  "version": "<= current_version = effective_version>",
  "runtime_version": "<app-package overlay 的 VERSION，可能是旧的>",
  "current_source": "base | app-package | docker-image",
  "base_version": "<镜像内置 VERSION>",
  "effective_version": "<max(runtime, base)>",
  "overlay_active": true,
  "overlay_is_outdated": false,
  "status_note": "当前已更新到 1.1.01。"
}
```

- **`version` 与 `effective_version` 恒相等**（`updater.py:247,251` 都赋 `effective_version`）。它们是两个字段但同一个值，前端只读 `version`。
- 这是**公开接口**（`security.py:39` 的公开白名单里包含 `/api/version`），不需要任何 token。DIFF-015 把它从 updater 挪到 host，**字段名、字段顺序、取值来源规则必须完全相同**；`overlay_active` / `overlay_is_outdated` / `status_note` 的语义依赖"运行中的应用包 vs 镜像内置版本"这两个真实来源，host 必须自己在启动时读 `VERSION` 与 `releases/current`，不能退化成只返回一个版本号。
- 金标 `updater.status_contract.json → api_version_response` 记录两组 state → response 的完整键序。
- 其余 5 条路由见 §2。

---

### Q6 · 更新分档 A/B/C 的现状

**结论：Python 没有 04 §5 的三档判定。它只有"二选一 + 一个前置闸门"，而且**档位不是据此算出来的**。**

| 04 §5 档位 | Python 现有的对应物 | 证据 |
|---|---|---|
| **A 热替换** | **不存在**。Python 的应用包更新一律是"解压到 `releases/<ver>/` + 重启进程"，等价于 B 档。 | `updater.py:1034-1102` |
| **B 应用包重启** | 就是 `perform_app_package_update()`；`update_type = "app-package"`。 | 同上 |
| **C 完整镜像** | 只能由调用方显式传 `mode="docker-image"` 触发（`perform_update`，`:1942-1953`），或 release 声明 `requires_image_update` / `base_api > 1` 时**拒绝**应用包更新并让用户改走镜像（`_build_release_entry`，`:829-839`；`perform_app_package_update`，`:1042-1050`）。 | 同上 |

`manifest.json` 目前只有 `version / base_api / requires_image_update / reason / archive / sha256 / size / notes`（`scripts/build-app-package.sh:47-57`），**没有** 04 §5 要求的"按模块列出的 sha256 + `state_version`"，所以 A 档在数据上无法判定。

**因此**：Rust 的 A/B/C 判定是**新增能力**，必须登记为 DIFF——见 §6 D-03，建议编号 **DIFF-055（待批准）**。它不改变任何现有响应字段，只决定"这次更新是否需要重启"，属于新增内部行为；但它会改变 `/api/update/status` 的 `update_type` 取值集合（A 档不应再写 `app-package`），必须由总协调批准后 E16 才能实现。

`BASE_API_VERSION = 1`（`updater.py:41`），切换时升为 2（ADR-009）。

---

## 1. 范围

### 1.1 Python 来源（函数级，附 file:line）

| 文件 | 函数 / 常量 | 行 | 本卡用途 |
|---|---|---|---|
| `backend/app/updater.py` | 版本工具：`_normalize_version` `:258`、`get_current_version` `:179`、`get_base_version` `:192`、`get_current_source` `:205`、`get_version_state` `:216`、`_get_running_image_tag` `:142` | 142-266 | Q1、§3.1 |
| | 远端版本：`fetch_github_releases` `:272`、`fetch_dockerhub_tags` `:305`、`_extract_version_from_image_config` `:340`、`_select_registry_manifest` `:360`、`fetch_dockerhub_latest_baseline` `:431`、`_parse_remote_timestamp` `:460`、`_build_latest_sync_warning` `:479`、`fetch_github_release_body` `:523` | 272-546 | §3.2 |
| | release 条目：`_find_asset` `:788`、`_build_release_entry` `:812`、`_public_release_entry` `:862`、`_find_blocking_image_release` `:878`、`_image_gate_reason` `:900`、`_apply_image_update_gate` `:913`、`_get_release_entries` `:929`、`_get_release_entry` `:936`、`get_available_versions` `:946` | 788-974 | §3.2 |
| | 应用包：`_ensure_update_dirs` `:552`、`_read_pointer` `:557`、`_write_pointer` `:567`、`_is_valid_app_dir` `:572`、`_read_version_file` `:580`、`_is_app_package_release_dir` `:588`、`_cleanup_old_app_packages` `:595`、`can_rollback` `:645`、`_get_rollback_version` `:652`、`_safe_extract_tar` `:1007`、`_request_process_restart` `:1019`、`perform_app_package_update` `:1034`、`rollback_app_package` `:1105` | 552-1124 | Q2、§3.3 |
| | 状态文件：`_read_existing_update_status` `:661`、`_write_update_status` `:670`、`get_update_status` `:699`、`mark_update_success_after_restart` `:721` | 661-786 | §3.4 |
| | 脱敏与日志：`_is_sensitive_key` `:88`、`_redact_text` `:93`、`_redact_arg` `:104`、`_format_command_for_logs` `:111`、`_format_helper_command_for_logs` `:115`、`_redact_logs` `:136`、`_trim_update_logs` `:1127` | 88-137、1127 | §5 |
| | Docker：`_check_docker_available` `:1180`、`_get_container_ids` `:1196`、`_inspect_container_config` `:1240`、`_iter_replayable_mounts` `:1293`、`_mount_spec` `:1315`、`_named_volume_names` `:1322`、`_yaml_dq` `:1330`、`_build_compose_yaml` `:1335`、`_build_docker_run_cmd` `:1481`、`_helper_log_mount` `:1586`、`_log_redirect_snippet` `:1600`、`_build_docker_run_script` `:1623`、`perform_docker_update` `:1698` | 1180-1939 | Q3、§4 |
| | 入口：`perform_update` `:1942` | | §2.2 |
| `backend/app/routers/update.py` | `api_version` `:15`、`api_update_check` `:31`、`api_update_perform` `:37`、`api_update_status` `:50`、`api_update_rollback` `:56`、`api_update_changelog` `:65` | 全部 69 行 | §2 |
| `docker/entrypoint.sh` | `read_pointer` `:12`、`valid_app_dir` `:19`、`read_version` `:24`、`version_weight` `:31`、`version_gt` `:45`、`choose_app_dir` `:49`、`terminate` `:81`、主循环 `:96-141` | 全部 142 行 | Q4、§3.5 |
| `scripts/build-app-package.sh` | `sha256_file` `:21`、`stat_size` `:29`、`write_manifest` `:33`、打包 `:61-99`、`.sha256` `:103` | 全部 115 行 | §3.6 |
| `scripts/push-docker-release.sh` | 版本元数据 → 构建标签 → `--push` `:12-70` | 全部 71 行 | §3.6（**只读，不执行**） |
| `backend/app/main.py` | `mark_update_success_after_restart()` 在 lifespan 的调用 `:60` | | §3.4 |
| `backend/app/security.py` | `/api/version` 在公开白名单 `:39` | | Q5 |
| `Dockerfile` | `MEDIATREE_BASE_DIR=/opt/mediatree/base` `:64`、`COPY VERSION /opt/mediatree/base/VERSION` `:58`、`ENTRYPOINT` 等价 `CMD` `:79` | | Q4 |
| `backend/tests/test_docker_update_safety.py` | 23 个用例 | 全部 431 行 | Q3 映射表 |

### 1.2 前端调用方

| 方法 / 组件 | 用途 |
|---|---|
| `api.checkUpdate()` → `/api/update/check` | 设置页更新面板与 15 分钟自动检查（`App.tsx`） |
| `api.getVersion()` → `/api/version` | 关于信息与版本显示 |
| `api.performUpdate(version, mode)` → `/api/update/perform` | "下载并更新" / "完整镜像更新" |
| `api.getUpdateStatus()` → `/api/update/status` | 进度轮询（`downloaded/total`） |
| `api.rollbackUpdate()` → `/api/update/rollback` | "回滚此版本" |
| `api.getChangelog(version)` → `/api/update/changelog` | 更新日志弹窗 |
| `Settings.tsx` | 渲染 `versions[].update_type` / `reason` / `requires_image_update`，据此显示"完整镜像更新"按钮 |

### 1.3 不在本规格范围内

- 上游 GitHub / DockerHub / Registry 的**真实网络行为**：一律回放或 mock。`fetch_github_releases` 等函数只记录"失败即空列表 + warning"的形状（§5.6）。
- `docker build` / `docker push` / release workflow 的**执行**。`push-docker-release.sh` 只记录它如何挑标签（§3.6），**红线 10 要求绝不执行**。
- 前端设置页的具体交互（归 F5）。
- Rust 应用包的 `manifest.json` 格式与 ed25519 签名（归 G3；本文只在 §3.6 列出与 Python 包的差异点）。
- 备份/恢复（B10）。

---

## 2. 对外接口

所有路由都在 `routers/update.py`。鉴权级别取自 `security.py`；**只有 `/api/version` 是公开的**。

### 2.1 `GET /api/version`（公开，无需 token）

- 无参数。响应见 Q5，8 个键固定顺序。
- 错误分支：无。文件读取失败一律降级为 `"unknown"`，不抛异常（`updater.py:179-202` 全 `try/except Exception: pass`）。
- 副作用：无（纯读）。**注意**：`get_current_source()` 在 `APP_SOURCE` 未设置且 `APP_DIR` 不在 `releases/` 下时会调用 `_get_running_image_tag()`，后者执行 `docker inspect`（5 秒超时，`updater.py:164-167`）。这是一个**公开接口触发的同步子进程**，见 §6 D-04。

### 2.2 `GET /api/update/check?include_registry_sync=false`（需会话）

- `include_registry_sync: bool = False`。
- 响应键（`updater.py:962-974`）：`current_version`、`current_source`、`base_version`、`effective_version`、`overlay_active`、`overlay_is_outdated`、`status_note`、`has_update`、`dockerhub_latest`、`latest_sync_warning`、`versions`。
- `versions` 只取前 **4** 条（`:973`），每条经 `_public_release_entry()` 过滤为 10 个字段（`:862-875`）。
- `dockerhub_latest` / `latest_sync_warning`：仅当 `include_registry_sync` 为真**且**首条 release 是 A 档应用包（`update_type == "app-package"` 且 `requires_image_update` 为假）时才探测，否则为 `null`（`:956-960`）。
- 错误分支：上游失败 → `fetch_github_releases` 返回 `[]` → `versions: []`、`has_update: false`，**不报错**。

### 2.3 `POST /api/update/perform`（需会话）

- Body：`{"version": str, "mode": str = "auto"}`。`version` 为空 → **400** `{"detail": "version required"}`（`routers/update.py:42-43`）。
- `mode` 取值：`"auto"` / `"app-package"` → 应用包；`"docker-image"` → 镜像；其它 → `{"ok": False, "error": "Unsupported update mode: {mode}"}`（`updater.py:1951-1952`）→ 路由转 **500**。
- 成功响应：`{"ok": true, "message": ..., "version": ..., "update_type": ...}`。
- 失败分支：`result["ok"]` 为假 → **500**，`detail = result["error"]`（`routers/update.py:45-46`）。
- **DIFF-053**：Rust 要区分类型——上游不可达 → 502/503，无可用版本 → 409，仅内部错误 → 500，**都保留 `detail` 字段**。

### 2.4 `GET /api/update/status`（需会话）

- 无参数。响应即 `status.json` 的 payload（§3.4），每次读取都重算 `can_rollback` / `rollback_version`。
- **隐式副作用**：若 `status == "error"` 且 `version` 存在，且当前 `effective_version >= norm(version)`，会**把状态改写成 `success` 并落盘**（`updater.py:703-712`）。这是一次 GET 触发的写。

### 2.5 `POST /api/update/rollback`（需会话）

- 无 body。成功 → 200 `{"ok": true, "message": ..., "version": ...}`；失败 → **400** `detail = result["error"]`（`routers/update.py:59-62`）。

### 2.6 `GET /api/update/changelog?version=<tag>`（需会话）

- `version` 必填（`Query(...)`）。响应 `{"version": <原样回显>, "body": <release body 去掉首尾空白>}`。
- 取 release body 时先试 `version` 本身，再试 `v` 前缀变体（`updater.py:526-534`）；全部失败 → `body: ""`，**不报错**。

---

## 3. 内部逻辑

### 3.1 版本基线与来源判定

分支表见 Q1。补充规则：

- `get_current_version()` 的候选顺序（`updater.py:181`）：`APP_DIR/VERSION` → `VERSION_FILE` → `BASE_APP_DIR/VERSION`。`VERSION_FILE` 在 import 时决定（`:36-38`）：容器内 `backend/VERSION`，开发环境仓库根 `VERSION`。
- `get_base_version()` 顺序（`:194`）：`BASE_APP_DIR/VERSION` → `VERSION_FILE`。**没有** `APP_DIR`。
- 两处都用 `read_text().strip()`，**不去 `v` 前缀**（与 `_read_version_file()` 不同，后者会 `lstrip("vV")`，见 `:580-585`）。所以 `VERSION` 里写 `v1.2.3` 时，`runtime_version` 字符串带 `v`，但比较不受影响。
- `get_current_source()`（`:205-213`）：`APP_SOURCE` 环境变量命中 `{base, app-package, docker-image}` 直接返回；否则若 `APP_DIR/VERSION` 存在且 `APP_DIR` 路径以 `RELEASES_DIR` 开头 → `app-package`；否则若 `_get_running_image_tag()` 非空 → `docker-image`；否则 `base`。
- **`_get_running_image_tag()` 的 tag 处理**（`:169-173`）：去掉 `latest`，`lstrip("vV")`。

### 3.2 远端版本与闸门

- `_build_release_entry()` 的判定顺序（`updater.py:812-859`）：manifest 拿不到 → `requires_image = True`（缺省），`reason` 三选一；`base_api > BASE_API_VERSION` → 强制 `requires_image = True` 并覆盖 `reason`；无 `.tar.gz` 资产 → 同样；`update_type = "docker-image-required" if requires_image else "app-package"`。
- `size` 的取值优先级（`:850`）：`manifest.size` → `archive.size` → `0`。
- `_get_release_entries()` 按 `norm(version)` 降序排（`:932`）。
- `_apply_image_update_gate()`（`:913-926`）：只对**本来不是** image-required 的条目加闸；加闸时同时改 `update_type`、`required_image_version`、`reason`。
- `_build_latest_sync_warning()`（`:479-517`）的两级证据：双方都有版本号时只比版本；只有一方有版本号时退化为比 `published_at`（`_parse_remote_timestamp`，ISO 8601，无时区按 UTC）。`evidence` 字段记录用的是哪一种。
- `_extract_version_from_image_config()`（`:340-357`）按 `_DOCKER_VERSION_LABELS` 顺序取 label，再退回 `Env` 里的 `MEDIATREE_VERSION`。
- `_select_registry_manifest()`（`:360-372`）优先 `linux/amd64`、再 `linux/arm64`、再任意 `linux`、最后第一个。

### 3.3 应用包安装

分支表见 Q2。补充边界：

- `_safe_extract_tar()`（`:1007-1016`）**先遍历全部成员做路径检查，再 `extractall`**。检查用 `(target / member.name).resolve()` 与 `target.resolve()` 比较，能挡住 `../` 和绝对路径。**但挡不住"符号链接成员 + 后续成员穿过它"**，见 §6 D-05（实测已写出目标目录之外）。
- `_APP_PACKAGE_DIR_RE`（`:64`）：`^v?\d+(?:\.\d+){1,3}(?:[-_][A-Za-z0-9][A-Za-z0-9._-]*)?$`。`1.1`、`1.2.3.4`、`1.1.02-beta.1`、`1.1.02_test` 都匹配；`latest`、`current`、`.hidden`、`1.1.02-`（尾部空）不匹配。
- `.staging` 后缀在匹配前被 `removesuffix` 去掉（`:590-592`），所以清理时能识别半成品目录。
- `_read_pointer()` 读第一行并 `strip()`；`_write_pointer()` 写 `value.strip() + "\n"`（`:569`）。空文件返回 `""`。
- 指针先写 `previous` 再写 `current`（`:1081` / `:1088`），中间没有原子性保证，崩溃窗口见 §6 D-06。

### 3.4 状态文件 `status.json`

`_write_update_status()`（`updater.py:670-696`）的 payload 固定 10 个键：

```
status, version, downloaded, total, message,
update_type, logs, can_rollback, rollback_version, updated_at
```

- `update_type` 空参时**继承旧值**（`:687`）。
- `logs`：`status == "idle"` 时强制 `[]`；否则用传入值，未传则继承旧值（`:688`）。
- `updated_at = int(time.time())`（`:691`）。
- 写入用 `tmp.write_text` + `tmp.replace()`（`:693-695`），比 config.json 更安全。
- **`get_update_status()` 会改状态**（Q5 的 §2.4）：`error` + `version` 且已达成 → 改写为 `success`，`logs` 清空，`message = "更新已完成。"`（`:703-712`）。
- `_trim_update_logs()` 保留最后 **120** 行，并**再脱敏一次**（`_redact_logs`，`:1127-1128`）。
- 状态机的可达状态：`idle` / `downloading` / `verifying` / `installing` / `restarting` / `success` / `error`（从 `_write_update_status` 的全部调用点汇总）。

### 3.5 entrypoint 选择

见 Q4。补充：

- 主循环 `while :; do` 每次重启都重新 `choose_app_dir()`（`:96-97`），所以改指针后不需要重启 entrypoint。
- `terminate()` 收到 TERM/INT 会 `kill` 子进程并 `exit 143`（`:81-87`）。
- `MEDIATREE_ENTRYPOINT_PRINT_CHOICE=1` 时只打印选择结果并退出（`:91-94`），这是唯一无需真启动的探测入口。

### 3.6 打包与发布

- `scripts/build-app-package.sh`：`PKG_DIR/app` ← `backend/app`；`requirements.txt` / `constraints.txt`；`frontend/dist`；`VERSION`；清 `__pycache__` / `*.pyc|pyo|map|.DS_Store`；`manifest.json` 固定 8 个键且 `base_api: 1`（`:47-57`）；tar 用 `gzip mtime=0` + `tarfile` 里 `uid/gid=0, uname/gname="", mtime=0` + 按 arcname 排序，**保证可复现**（`:83-98`）；另出 `<ver>.sha256`（内容 `"<sha>  mediatree-app-<ver>.tar.gz\n"`，`:103`）。
- `scripts/push-docker-release.sh`：从 `.github/release-metadata.json` 读 `requires_image_update`；**true 时同时打 `<version>` 和 `latest`，false 时只打 `latest`**（`:57-61`）。这与 `CLAUDE.md` 的发布规则一致，也是"每次发布都刷新 `latest`"的实现点。
- Rust 差异（G3 负责）：应用包内**没有** `app/main.py`；加 `manifest.base_api: 2`、按模块的 sha256、`state_version`、ed25519 签名；`keys/` 不进包（`05-data-compat.md` §7）。

### 3.7 默认值与内部策略

| 常量 | 值 | 位置 | 是否用户可配 |
|---|---|---|---|
| `BASE_API_VERSION` | `1`（切换后 `2`） | `updater.py:41` | 否 |
| `_CONTAINER_SETTLE_SECONDS` | `15` | `:60` | 否 |
| `HELPER_LOG_MOUNT_TARGET` | `/out` | `:52` | 否 |
| `_PREV_CONTAINER_SUFFIX` | `_mediatree_prev` | `:53` | 否 |
| `_trim_update_logs` limit | `120` 行 | `:1127` | 否 |
| pull 超时 / helper 拉取超时 / inspect 超时 | `300` / `120` / `10` 秒 | `:1779`、`:1818`、`:1253` | 否 |
| `_get_running_image_tag` inspect 超时 | `5` 秒 | `:166` | 否 |
| `versions` 条数上限 | `4` | `:973` | 否 |
| 文件下载超时 | `1800` 秒 | `:991` | 否 |
| 下载分块 | `256 KiB` | `:997` | 否 |
| GitHub release 抓取条数 | `max_count=4`（默认）/ `30`（内部） | `:272`、`:929` | 否 |
| 每次 status 写入 | 每个下载分块一次 | `:1003` | 否 |

### 3.8 并发

- app-package：单协程顺序执行；`_request_process_restart` 起一个 daemon 线程 `sleep(1)` 后 `os._exit(0)`（`:1027-1031`）。**没有互斥锁**——两个并发 `/api/update/perform` 会同时写 staging 目录，见 §6 D-07。
- docker：`_run_command_with_update_logs` 用 `asyncio.wait_for` 包 `gather(consume(stdout), consume(stderr), process.wait())`（`:1162-1165`），超时 `process.kill()` 后抛 `TimeoutExpired` → 上层 `except asyncio.TimeoutError` 写 `操作超时（5分钟），请检查网络连接`（`:1919-1928`）。
- 两个 helper 都是 `Popen(start_new_session=True)`，即**脱离当前进程组**，所以本进程被容器停止时 helper 仍会完成交换。

### 3.9 时间与时区

- 只有 `updated_at`（Unix 秒）与 helper 脚本里的 `date -u '+%Y-%m-%dT%H:%M:%SZ'` 涉及时间，**都不依赖本地时区**。`_parse_remote_timestamp` 对无时区的 ISO 串按 UTC 处理（`:466-468`）。

---

## 4. Docker 回放（本文最核心的一节）

### 4.1 场景清单（21 个，金标 `docker.inspect.json` / `docker.compose_yaml.json` / `docker.run_cmd.json` / `docker.run_script.json` / `docker.leak_scan.json`）

| ID | 覆盖点 |
|---|---|
| `S01_bind_only_minimal` | 最简单的 docker-run 部署：单个只读 bind，无任何加固项 |
| `S02_named_data_volume` | compose 示例：具名卷 + `Mode=z` |
| `S03_mixed_named_and_bind` | 2 具名卷 + 2 bind（`ro` / `ro,z`） |
| `S04_anonymous_volume_skipped` | 匿名卷必须跳过 |
| `S05_puid_pgid_user` | `user: "1026:100"` |
| `S06_hardening` | 多个 `security_opt` + 多个 `group_add` |
| `S07_devices` | `rwm` 与 `rw` 两种 cgroup 权限 |
| `S08_extra_hosts` | 两个 `extra_hosts` |
| `S09_log_config_journald` | 非 `json-file` 驱动：`--log-driver` + `--log-opt` 都出 |
| `S10_log_config_jsonfile_options` | `json-file` **带** options：docker run 不出 `--log-driver`，compose 出 |
| `S11_compose_managed_compose_file` | 跳过 `COMPOSE_FILE=` 环境变量与 `/compose.yml` 挂载 |
| `S12_plain_run_flags` | `privileged` + `cap_add` ×2 + `network_mode=host` |
| `S13_restart_policy_only` | 无端口：compose 不得出现空 `ports:` |
| `S14_ports_multi_binding` | 同一容器端口两个 host 绑定 + udp + 指定 HostIp |
| `S15_ipv6_host_ip` | IPv6 HostIp（`::1:27580:80`，**这是 compose 语法陷阱**，见 D-08） |
| `S16_group_add_numeric` | `group_add: [44, 109]`（整数，需要 `str()`） |
| `S17_secrets_with_specials` | 空格 / 分号 / 美元 / 反引号 / 反斜杠 / 引号 的密码 |
| `S18_quotes_in_mount_and_hosts` | 挂载路径和 extra_hosts 里带双引号 → `_yaml_dq` 转义 |
| `S19_unnamed_container` | 无容器名：compose 用服务名，run 不写 `--name`（脚本会 `rename ''`，见 D-09） |
| `S20_stop_timeout_zero_and_empty_logconfig` | `stop_timeout=0`、空 `LogConfig` 都不输出 |
| `S21_mount_without_destination` | 空 Destination 丢弃、`/compose.yml` 丢弃、**`tmpfs` 类型整条跳过** |

### 4.2 `_inspect_container_config()` 的 9 条采集规则

（键表见 Q3；这里给"为什么必须是这 9 类"）

| 规则 | 内容 | 证据 |
|---|---|---|
| RULE-INSPECT-1 | 具名卷必须进 `mounts`（`Type=volume` 保留 `Name`） | `:1272` |
| RULE-INSPECT-2 | `Config.User` → `user` | `:1276` |
| RULE-INSPECT-3 | `HostConfig.SecurityOpt` → `security_opt` | `:1277` |
| RULE-INSPECT-4 | `HostConfig.GroupAdd` → `group_add` | `:1278` |
| RULE-INSPECT-5 | `HostConfig.Init` → `init = bool(...)` | `:1279` |
| RULE-INSPECT-6 | `Config.StopTimeout` → `stop_timeout`（`or 0`） | `:1280` |
| RULE-INSPECT-7 | `HostConfig.LogConfig` → `log_config` | `:1281` |
| RULE-INSPECT-8 | `HostConfig.Devices` → `devices` | `:1282` |
| RULE-INSPECT-9 | `HostConfig.ExtraHosts` → `extra_hosts` | `:1283` |

另加 RULE-INSPECT-10：compose 归属由 label `com.docker.compose.project` 判定（`:1264`、`:1285-1287`），`service` 单独取。

### 4.3 `_build_compose_yaml()` 的逐条生成规则（RULE-COMPOSE-*）

| 规则 | 生成内容 | 证据 |
|---|---|---|
| RULE-COMPOSE-1 | 首行 `services:`，服务名行 `  {service}:`，**不加引号**；`service = compose_service or name or "mediatree"` | `:1343-1344` |
| RULE-COMPOSE-2 | `    image: zasenjc/mediatree:{tag}`（不加引号） | `:1345` |
| RULE-COMPOSE-3 | `container_name` / `restart` / `user` / `network_mode` 用双引号；`init: true` / `privileged: true` 不加 | `:1347-1354, 1393-1399, 1410-1428` |
| RULE-COMPOSE-4 | 加固段顺序固定：`user` → `group_add` → `security_opt` → `init` → `stop_grace_period` → `devices` → `extra_hosts` | `:1408-1453` |
| RULE-COMPOSE-5 | `stop_grace_period: "{int(stop_timeout)}s"` | `:1429-1431` |
| RULE-COMPOSE-6 | 顶层 `volumes:` + 每个具名卷 `  "{name}":` / `    external: true`；前面留**一个空行** | `:1467-1476` |
| RULE-COMPOSE-7 | `logging:` 的触发条件是 `(driver and driver != "json-file") or log_opts`——`json-file` 但**有** options 时仍输出（`driver` 行也一并输出） | `:1455-1465` |
| RULE-COMPOSE-8 | `ports` 只在非空时出现；每条形如 `"{host_ip}:{host_port}:{port}"` 或 `"{host_port}:{port}"`（HostIp 为空串视为无） | `:1356-1368` |
| RULE-COMPOSE-9 | 值一律经 `_yaml_dq()`：只把 `\` → `\\`、`"` → `\"`，**不处理 `$` 和 `:`** | `:1330-1332` |
| RULE-COMPOSE-10 | 输出以 `"\n"` 结尾，行内无尾随空格 | `:1478`（金标断言 `ends_with_newline` / `lines_have_no_trailing_space`） |

`environment` 逐条原样输出（`:1379-1390`），**跳过 `COMPOSE_FILE=` 前缀**（`:1384`）。

### 4.4 `_build_docker_run_cmd()` 的规则（RULE-RUN-* / RULE-MOUNT-*）

| 规则 | 内容 | 证据 |
|---|---|---|
| RULE-RUN-1 | argv 顺序固定：`docker run -d` → `--name` → `--restart` → `-p`×n → `-v`×n → `-e`×n → `--network` → `--privileged` → `--cap-add`×n → `--user` → `--group-add`×n → `--security-opt`×n → `--init` → `--stop-timeout` → `--device`×n → `--add-host`×n → `--log-driver` → `--log-opt`×n → `-l`×n → image | `:1489-1581` |
| RULE-RUN-2 | 八个加固开关的**取值形态**：`--stop-timeout {int}`（不带 `s`）、`--device {host}:{in}:{perms}`（perms 为 `rwm` 时省略后缀）、`--add-host {raw}` | `:1551-1567` |
| RULE-RUN-3 | `--log-driver` 仅在 `driver != "json-file"` 时输出，但 `--log-opt` 无条件输出全部 config | `:1569-1574` |
| RULE-RUN-4 | **所有 label 都回放**，包括空值 `com.docker.compose.project=`（这是现状，见 D-10） | `:1576-1578` |
| RULE-RUN-5 | `network_mode` 为 `""` / `bridge` / `default` 时不输出 | `:1524-1527` |
| RULE-MOUNT-1 | `_mount_spec`：`"{src}:{dst}"`，`mode` 非空且不是 `rw` 时追加 `":{mode}"` | `:1315-1319` |
| RULE-MOUNT-2 | bind 用 `Source`，具名卷用 `Name`，**其它类型（含匿名卷、tmpfs）跳过**；`src`/`dst` 任一为空跳过；`dst == "/compose.yml"` 跳过 | `:1301-1312` |
| RULE-MOUNT-3 | `_iter_replayable_mounts` 是 `_build_compose_yaml` / `_build_docker_run_cmd` / `_helper_log_mount` **三个生成器的唯一挂载来源**——改一处必须三处同时变 | `:1371-1374`、`:1515-1516`、`:1594-1597` |

### 4.5 `_build_docker_run_script()` 的规则（RULE-SWAP-*）

| 规则 | 内容 | 证据 |
|---|---|---|
| RULE-SWAP-1 | `set -u` 开头；日志片段紧随其后 | `:1662-1663` |
| RULE-SWAP-2 | `docker rename NAME PREV` 必须在 `docker run` 之前 | `:1669` vs `:1672` |
| RULE-SWAP-3 | 回滚序列固定：`docker rm -f NAME` → `docker rename PREV NAME && docker start NAME` → `echo 'rollback finished'` | `:1653-1659` |
| RULE-SWAP-4 | `docker rm -f PREV`（成功路径）只在 `alive=1` 分支里，且包在 `if [ "$had_prev" = 1 ]` 中 | `:1685-1687` |
| RULE-SWAP-5 | 每次 `sleep 1` 后查 `State.Running`，非 `true` 立即 break | `:1677-1680` |
| RULE-SWAP-6 | 查 `RestartCount`，非 `0` 立即 break | `:1681-1682` |
| RULE-SWAP-7 | 两条失败路径（run 非 0 / 没活下来）都调 `rollback` | `:1688-1694` |
| RULE-SWAP-8 | 成功/失败都不能让脚本非零退出（`06` 的 `if...fi` 而非 `&&`） | 金标 6 个场景 `returncode == 0` |
| RULE-SWAP-9 | 执行命令用 `shlex.quote` 逐参数拼接（`" ".join(shlex.quote(part) for part in run_cmd)`），**绝不使用 `_format_command_for_logs`** | `:1645` |

### 4.6 helper 日志挂载（RULE-HELPER-*）

| 规则 | 内容 | 证据 |
|---|---|---|
| RULE-HELPER-1 | 遍历 `_iter_replayable_mounts`，找 `dst.rstrip("/") == str(DATA_DIR).rstrip("/")` 的第一条，返回 `["-v", f"{src}:{HELPER_LOG_MOUNT_TARGET}"]` | `:1594-1596` |
| RULE-HELPER-2 | 找不到返回 `[]`（此时 helper 输出进 `DEVNULL`，失败不可诊断） | `:1597` |
| RULE-HELPER-3 | 具名卷和 bind 都能作为 src——**这正是"数据卷是具名卷也能看到日志"的原因** | 金标 `docker.helper.json` |

金标覆盖 6 个场景 × 3 个 `DATA_DIR` 取值（`/app/data`、`/data`、`/app/data/`），验证尾部斜杠被 `rstrip` 归一化。

### 4.6.1 `rollback_container` 的判定口径（金标 `docker.shell_behaviour.json`）

"回滚容器有没有被销毁"不能用"日志里有没有出现 `rm -f PREV`"来判断——脚本**开头**就会清一次残留的 PREV。金标的判定是：

```
discarded_after_settle = 存在某个 rm -f PREV 的调用序号 > 第一次 inspect 的调用序号
matches_expected       = discarded_after_settle == 该场景的期望值
```

6 个场景的期望值：只有 `healthy_container_discards_rollback` 为 `true`；中途死亡、重启循环、run 失败、rename 失败、两者都失败都为 `false`。全部 `matches_expected == true` 是本节的验收条件。

### 4.7 日志重定向片段（RULE-LOG-*）

| 规则 | 内容 | 证据 |
|---|---|---|
| RULE-LOG-1 | 可写时把**后续所有** stdout/stderr 追加到 `/out/updates/docker-update.log` | `:1619` |
| RULE-LOG-2 | 探针必须是子 shell 形式 `if (exec >>LOG) 2>/dev/null; then ...; fi`——`exec` 与 `:` 都是 POSIX **特殊内建**，重定向失败会在 `\|\|` 之前终止非交互 shell（BusyBox ash / dash 均如此，bash 不然，所以在 macOS 上"看起来正常"） | docstring `:1600-1614` |
| RULE-LOG-3 | `mkdir -p /out/updates 2>/dev/null;` 先跑，失败也不影响后续 | `:1618` |

金标的 `log_redirection` 两个用例用**真实 dash** 执行：`blocked`（挂载点是普通文件，`mkdir -p` 必失败）与 `writable`。断言：前者 `swap_executed == true` 且 stdout 有输出；后者 `log_written == true` 且 stdout 为空。

---

## 5. 安全（独立一节，本卡最重要的验收面）

### 5.1 威胁模型

更新器是整个后端唯一**把用户环境变量写进 shell 脚本并执行**的地方。它同时满足三个危险条件：

1. 输入来自 `docker inspect`，其中 `Config.Env` 常含 `AUTH_PASS` / `TMDB_ACCESS_TOKEN`；
2. 输出是一个由 `sh -c` 执行的字符串；
3. 执行发生在容器替换过程中——**一旦写错，用户的服务会以错误凭据起来，或者根本起不来**。

因此安全要求不是"尽量脱敏"，而是**两条互斥的处理路径，任何交叉都是缺陷**：

| 用途 | 函数 | 规则 |
|---|---|---|
| **执行**（进 `sh -c`） | `_build_docker_run_script()` | 真实值 + `shlex.quote` 逐参数。**不得**经过任何 `_redact_*` |
| **日志/状态**（进 `logs[]`、`status.json`、logger） | `_format_command_for_logs()` / `_format_helper_command_for_logs()` / `_redact_text()` / `_trim_update_logs()` | 只给日志。helper 的脚本参数替换成字面量 `<helper script>` |

### 5.2 SEC-1 · 执行脚本必须是真实值

- `_build_docker_run_script()` 用 `run_cmd_str = " ".join(shlex.quote(part) for part in run_cmd)`（`updater.py:1645`）。
- 反例（历史缺陷）：把 `_format_command_for_logs(run_cmd)` 拼进脚本 → 新容器拿到 `AUTH_PASS=***`。CLAUDE.md "Full-image rebuild fidelity" 明确写了这条。
- 金标断言（`docker.leak_scan.json`）：21 个场景中，**每个含敏感值的场景**都必须满足
  - `script_contains_raw_secret` 全为 `true`；
  - `script_contains_redaction_placeholder` 全为 `false`（`docker.run_script.json` 的 `redacted_placeholders_present`）；
  - `compose_contains_raw_secret` 全为 `true`（compose 文件也是执行输入）。
- `S17_secrets_with_specials` 专门用 `Cor rect;horse` / `a$b\`c\d"e` 这类值验证 `shlex.quote` 的双引号包裹确实成立。

### 5.3 SEC-2 · 日志必须是 `***`

- `_redact_arg()`（`:104-108`）：按**第一个 `=`** 切分；key 命中 `_SENSITIVE_ENV_MARKERS` 且值非空 → `{key}=***`；值空 → 原样返回。
- `_format_command_for_logs()`（`:111-113`）：逐参数 `_redact_arg` 后 `shlex.quote` 再 join。**先脱敏再引用**，所以 `AUTH_PASS=***` 在 argv 里是单个 token。
- 金标 `updater.redaction.json` 固定 13 个 argv 用例与 14 个文本用例（含 `AUTH_USER=admin` 也被打码——因为 `AUTH` 在标记表里）。

### 5.4 SEC-3 · helper 命令必须替换脚本参数

`_format_helper_command_for_logs()`（`:115-133`）的存在理由（docstring `:116-130`，这是本项目写最细的一段注释）：

- 脚本里**必然**带着真实环境变量（SEC-1 的要求），所以它绝不能进日志；
- 两层脱敏都救不了它：`_redact_arg` 会把整个脚本当成一个 token，按第一个 `=`（脚本里的 `had_prev=0`）切分，判定 key `had_prev` 不敏感 → **原样返回**；`_redact_text` 的值模式 `[^'"\s,;]+` 遇到空格/逗号/分号/引号就停 → `AUTH_PASS=Cor rect;horse` 曾被持久化成 `AUTH_PASS=*** rect;horse`；以 `;` 开头的值更是**完全匹配不到**，整段保留。
- 实现：`if len(cmd) >= 2 and cmd[-2] == "-c": cmd = cmd[:-1] + ["<helper script>"]`，再走普通 `_format_command_for_logs`。
- 金标 `updater.redaction.json → format_helper_command_for_logs` 固定 4 个用例；`docker.leak_scan.json` 对每个场景断言 `helper_log_line_contains_raw_secret` 全为 `false` 且 `trimmed_logs_contain_raw_secret` 全为 `false`。

### 5.5 SEC-4 · 可诊断性与可追溯性

脱敏不能把日志抹成无用信息。替换后的行必须仍然可读：`docker run --rm -v /var/run/docker.sock:/var/run/docker.sock docker:cli sh -c '<helper script>'`（金标 `format_helper_command_for_logs.run_helper`）。`_trim_update_logs()` 上限 120 行，避免 status.json 无界增长。

### 5.6 SEC-5 · 其它输入边界

| 边界 | 规则 | 证据 |
|---|---|---|
| 版本号命令注入 | 拒绝 `;&\|\$\`\\\n\r`；`perform_app_package_update` 与 `perform_docker_update` **都**校验 | `:1036-1037`、`:1715-1716`；金标 `perform_forbidden_versions` 4 个用例 |
| 归档路径穿越 | `../` 与绝对路径被拒 | `:1010-1015`；金标 `safe_extract_tar` 的 `parent_escape` / `absolute_path` |
| 归档符号链接穿越 | **当前未防住**（实测写出目标外） | §6 D-05；金标 `symlink_parent_escape.wrote_outside_target == true` |
| 上游内容 | 全部 `try/except` → 空结果 + warning，不抛给用户 | `:297-299`、`:328-330`、`:454-456`、`:543-545` |
| docker socket | 不存在时给出固定中文提示，不尝试其它路径 | `:1182-1186` |

**日志与 `status.json` 中不得出现密码或 token 原文**——这条在本文由 SEC-2/SEC-3 + 金标 `docker.leak_scan.json` 的 `violations: []` 机械保证；金标生成时若出现任何一条违规会记录在 `violations` 中，评审者只需看这一个字段。

---

## 6. 可疑行为（先登记，批准前按 Python 原样实现）

| # | 现象 | 证据 | 建议 | DIFF |
|---|---|---|---|---|
| D-01 | **13 类容器配置根本没有被捕获**，完整镜像更新后静默丢失：`Config.Cmd` / `Entrypoint` / `Healthcheck` / `WorkingDir` / `Hostname` / `Dns` / `Ulimits` / `Sysctls` / `Tmpfs` / `ReadonlyRootfs` / `PidMode` / `IpcMode` / `Resources`（CPU/内存限制） | `updater.py:1266-1288` 的 21 个键 | Rust 的 `ContainerConfig` 要么补齐并登记为行为改善，要么在 spec 中明确"已知不回放"并在更新前给用户警告。补全会**改变**生成的 compose/run 文本，会让本文的字节金标失效，必须与 E16 同步决定 | 待登记 |
| D-02 | **`version_weight()` 把 `08`/`09` 当八进制**：`1.0.08`、`1.0.09`、`1.1.08`、`1.1.09` 会让 `printf '%d'` 报 "not completely converted" 并返回 `1000000`（等于 `1.0.0`），`version_gt` 因此比较错误 | `docker/entrypoint.sh:42`；实测 dash 与 bash 均如此（金标 `entrypoint.selection.json → known_defect`，`version_weight` 表里这几个值记为 `null`） | 版本规则要求"不跳号"，但 `1.0.08` 是合法三段式。Rust 用 `u32` 解析即可自然修正；这是**用户可见的修复**（补丁号 ≥ 8 时不再误判镜像更旧） | **建议 DIFF-056（待批准）** |
| D-03 | **04 §5 的三档判定不存在**（Q6） | `updater.py:1942-1953`、`:1034-1102`；`scripts/build-app-package.sh:47-57` 无 `state_version` / 模块 sha256 | Rust 新增 A/B/C 判定；`/api/update/status` 的 `update_type` 取值集合随之扩展 | **建议 DIFF-055（待批准）** |
| D-04 | **公开接口 `/api/version` 会触发同步 `docker inspect`**（5 秒超时），首屏或健康检查高峰期可能被拖慢 | `updater.py:211` → `:164-167`；`security.py:39` 放行 | host 提供 `/api/version` 时把镜像 tag 的探测移到启动时缓存一次（DIFF-015 的自然延伸，无需新编号，但要在 C4c 的验收里写明"公开接口不得启动子进程"） | 归 DIFF-015 |
| D-05 | **`_safe_extract_tar` 挡不住符号链接穿越**：归档里先放一个指向目标外的 symlink 成员，再放 `link/escaped.txt`，`extractall` 会写到链接指向的位置（实测已写出 `/tmp` 之外的 `escaped.txt`） | `updater.py:1007-1016`；金标 `app_package.fs_flow.json → safe_extract_tar[symlink_parent_escape].wrote_outside_target == true` | 解包前拒绝任何 `SYMTYPE` / `LNKTYPE` 成员（应用包本来就不需要链接），或解包后用 `lstat` 复查。**这是安全缺陷，建议优先修** | **建议 DIFF-057（待批准，安全）** |
| D-06 | 指针写入不原子：先写 `previous` 再写 `current`；两者之间崩溃会留下"previous 指向新包、current 还指向旧包"的状态 | `updater.py:1079-1088` | 用 `previous.tmp` + `rename` 或写一个 `state.json` 一次性提交 | 待登记 |
| D-07 | 并发的 `/api/update/perform` 没有互斥：两个请求会同时写同一个 `<ver>.staging`，一个的 `shutil.rmtree` 可能删掉另一个正在解压的目录 | `updater.py:1059-1088` 无锁 | 用文件锁或 runtime.db 的任务租约（C6 提供） | 待登记 |
| D-08 | IPv6 HostIp 直接拼成 `"::1:27580:80"`，**compose 与 docker run 都要求 `[::1]:27580:80`**（方括号） | `updater.py:1366`、`:1510` | Rust 用 `is_ipv6` 判断后加方括号。会改变文本金标 | 待登记 |
| D-09 | `name` 为空时脚本生成 `docker rename '' _mediatree_prev`，必然失败，但后续仍继续 run（`had_prev=0`），结果是**没有回滚容器**。`docker run` 本身没有 `--name`，所以能起一个随机名容器 | `updater.py:1642-1644`；金标 `docker.run_script.json → S19.prev_container == "_mediatree_prev"` | Rust 在 name 为空时直接拒绝执行镜像更新并给出中文原因 | 待登记 |
| D-10 | 所有 label 都回放，包括空值 `com.docker.compose.project=`，会生成 `-l "com.docker.compose.project="` | `updater.py:1576-1578` | 过滤空值（注意 `_is_compose_managed` 已把空 project 判为非 compose） | 待登记 |
| D-11 | `security_opt` 与 `group_add` 在 compose 里是**字符串数组**（`"44"`），在 run 里是裸参数（`44`）；两者对 Docker 都合法，但形态不同 | `updater.py:1418`、`:1543` | 保留（金标已固定），Rust 不要"顺手统一" | 无 |
| D-12 | `/api/update/status` 这个 GET 会写文件（状态从 `error` 洗成 `success`） | `updater.py:703-712` | 保留行为（前端依赖它清掉陈旧错误），但 Rust 实现要走 storaged 的写通道，不能读接口直接落盘 | 待登记 |
| D-13 | `_inspect_container_config` 的 `binds` 被采集但**从不使用**；`_iter_replayable_mounts` 只用 `Mounts` | `updater.py:1271` vs `:1301` | Rust 可以直接不采集 `binds`（减少一个误以为"已回放"的陷阱） | 无 |

**批准前一律按 Python 行为实现**（`06-collaboration.md` §2）。D-02 / D-05 / D-03 三条建议由总协调在 E16 开工前定稿。

---

## 7. 金标说明

### 7.1 生成命令

```bash
PYTHONPATH=backend TZ=UTC python3.11 -I tools/golden/updater_delivery.py \
    --out fixtures/golden/updater_delivery/
```

外部依赖：**`/bin/dash` 必须存在**。`docker.shell_behaviour.json` 与 `docker.run_script.json` 里的可执行断言用 dash 跑真实脚本 + `docker` 桩；没有 dash 时脚本直接 `SystemExit`，**不会**退化成 bash（bash 会把 RULE-LOG-2 的历史缺陷掩盖成"通过"）。

### 7.2 输入集合

| 来源 | 数量 | 说明 |
|---|---|---|
| `docker inspect` 场景 | 21 | §4.1；含 1 个空配置（`empty_container`）与 7 个失败模式 |
| compose 文档 | 21 | 与场景一一对应，整段文本 + 行数组 + sha256 |
| `docker run` argv | 21 | argv + 日志行 |
| swap 脚本 | 21 | 整段文本 + 语句顺序探针（17 个探针） |
| shell 行为 | 7 | 6 个 settle 场景 + 1 个非保守场景；全部 exit 0 |
| 日志重定向 | 2 | `blocked` / `writable`，真实 dash 执行 |
| helper 日志挂载 | 18 | 6 场景 × 3 个 `DATA_DIR` |
| entrypoint 布局 | 11 | Q4 的判定树 |
| `version_weight` | 14 输入 / 6 比较 | 含 4 个八进制缺陷值 |
| 应用包安装流程 | 8 | 首次安装 / 升级 / sha 不匹配 / 结构无效 / 版本不匹配 / 解包失败 / 同版本重装 |
| 解包安全 | 5 | 正常 / `../` / 绝对路径 / 嵌套 / 符号链接穿越 |
| 回滚 | 5 | 上一版本 / `__base__` / 缺指针 / 无效目录 / previous==current |
| 状态契约 | 4 + 5 + 6 + 2 + 6 | status payload / get_update_status / mark_success / api_version / cleanup |
| release 条目 | 7 + 3 | `_build_release_entry` 7 例、`_public_release_entry` 3 例 |
| 脱敏 | 13 + 14 + 2 + 4 | argv / 文本 / 命令行 / helper 命令行 |
| 回归映射 | 23 | AST 交叉校验 |

### 7.3 输出文件（17 个）

| 文件 | 内容 | 关键字段 |
|---|---|---|
| `updater.constants.json` | 常量、禁用字符表、敏感键表 | `_CONTAINER_SETTLE_SECONDS`、`_FORBIDDEN_CHARS` |
| `updater.version_cmp.json` | `_normalize_version` 21 输入 + 12 组比较 | 含 `(1,1) != (1,1,0)` 的边界 |
| `updater.version_state.json` | `get_version_state` 8 个用例 | `effective_version`、`status_note` |
| `updater.available_versions.json` | `get_available_versions` 10 个用例 | `has_update`、`image_gate`、`latest_sync_warning` |
| `updater.release_entry.json` | `_build_release_entry` 7 例 + `_public_release_entry` 3 例 | `update_type`、`requires_image_update`、`reason` |
| `updater.redaction.json` | 脱敏矩阵 | `redact_arg` / `redact_text` / helper 行 |
| `updater.status_contract.json` | `status.json` / `/api/version` / 重启标记 / 清理 | 10 键 payload、8 键版本响应 |
| `docker.inspect.json` | 21 场景的 config + 失败模式 | 21 个 `captured_keys` |
| `docker.compose_yaml.json` | **21 份 compose 原文** | `text` / `sha256` / `lines` |
| `docker.run_cmd.json` | 21 条 argv | `argv` / `log_line` |
| `docker.run_script.json` | **21 份 swap 脚本原文** | `text` / `sha256` / `statement_order` |
| `docker.helper.json` | helper 日志挂载 + 日志片段 + 调用行 | `helper_log_mount`、`log_redirect_snippet` |
| `docker.leak_scan.json` | **泄漏扫描**（§5 的机械保证） | `violations: []` |
| `docker.shell_behaviour.json` | 7 个真实 dash 执行结果 + 2 个日志场景 | `outcome.returncode`、`rollback_container.matches_expected` |
| `entrypoint.selection.json` | 应用包选择 11 例 + `version_weight` | `choice.source`、`known_defect` |
| `app_package.fs_flow.json` | 安装/回滚/解包 | `install_flow`、`rollback_cases`、`safe_extract_tar` |
| `validation.test_mapping.json` | 23 个回归用例 → 本文小节 | `all_mapped: true` |

### 7.4 两次生成的 sha256

```
run 1: aggregate-sha256 7b644cb0fa596281ef9e66c9e0317420889b4ec931806dd163073f9eb74836de
run 2: aggregate-sha256 7b644cb0fa596281ef9e66c9e0317420889b4ec931806dd163073f9eb74836de
```

逐文件（`shasum -a 256`，按文件名排序）：

```
ba72ee25bebd4504721bed741e1a1ae635d791ee79f1b44fef21a1cd192ddb14  MANIFEST.json
d6a9d4694cf4eb5a01253744ffd470d8d7ea7975aca29023526cc727a44c6583  app_package.fs_flow.json
8a274ffbeba89489aae5cfd17a42acbfaabac8cc9161c2b38d7c19b89c1ee1de  docker.compose_yaml.json
253e7e9842382a6cd75b7e31c2115f61079c87d1cd1c47be6a1c3710ebe04ffa  docker.helper.json
a32b281124dd8a9eac314d8a9cba91fd49f3f5ebfaef02af1f57e7248c27c539  docker.inspect.json
2fcb375a1b990e7e7806f4ecc93f0f62279ea24b81ed88302ab2afefee993945  docker.leak_scan.json
8e567d7d980252785d7e42fa8c1bf195f35d29f38d26e3f43b3680ebcb37f51b  docker.run_cmd.json
37aff39b7fcdc50aead6602d540966a30e9bb3ba0ed7b4719a0d29bb271b4980  docker.run_script.json
dc8f6761f11046d7283ee00de73b6bddd5a3d14fc3e9667b1f2ddc5fa6f7e2ca  docker.shell_behaviour.json
2296710b912bcf2742a52c7a5ccad6692ce68b9e7463de1c69a2e42bb9735d3e  entrypoint.selection.json
4a6b29d5a1548bcac8f7bb87edc585303a75d57b9ff7a7faed11d6fb4698087a  updater.available_versions.json
d0c9bbbd284af11e66e06a8f1df90c2f7695e17195264d2fd6ea84baf64177f6  updater.constants.json
b19f57507a2396712325c7b6917cd7337c301bd5a1dce53eb767e4be755302ad  updater.redaction.json
da791c7015a1972c7e2cf81cd0d4722bbe5800c14746e8b6ab5d42de082effb8  updater.release_entry.json
b9b8e11e8bf39d3dae3004c0200e3189eb9e6c8fa50c0b43e30da0002775220c  updater.status_contract.json
db2fcc3caffd8096d66a32983d5571a82411db044d6df72e760adb0617fa6354  updater.version_cmp.json
a9e7a1a81040715c2eb23001ada25f2ff82ba734af85a9a23306cac2df4a8938  updater.version_state.json
dd0e3bfe9598fb46bb5ace845afb6d6a4bea6dff19f2574ea83bbc9883b25191  validation.test_mapping.json
```

### 7.5 确定性措施

- `TZ=UTC` 断言；`time.time()` 固定为 `1700000000`；`DATA_DIR` 固定为 `/app/data`。
- helper 脚本里的 `$(date -u ...)` 输出在落盘前归一化为 `[<UTC-TIMESTAMP>]`。
- 所有临时目录路径在落盘前归一化为 `<TMP>`（否则 `/var/folders/...` 会逐次变化）。
- 所有上游 HTTP 都被 mock；`docker` 二进制不需要，也不执行任何真实 docker 命令。
- JSON 以 `sort_keys=True, indent=1, ensure_ascii=False` 写出，UTF-8，`\n` 结尾。
- `logging.getLogger("mediatree")` 提升到 `CRITICAL`，避免故意失败的安装用例把 traceback 打到 stderr。

### 7.6 金标如何被 Rust 消费

`docker.compose_yaml.json` / `docker.run_script.json` / `docker.run_cmd.json` 的 `text` / `argv` 是**逐字节**期望值：Rust 测试读 `config` 字段重建输入，调用自己的生成函数，与 `text` 做字符串相等比较，失败时打印 diff。这是本卡给 E16 的主要产出——更新器最难的部分（文本生成）不再需要"靠测试断言几个子串"来验证。

`docker.leak_scan.json` 的 `violations` 必须为空，这是 §5 的机器可读验收。
