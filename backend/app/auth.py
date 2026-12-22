import hmac
import secrets

from .config import settings
from .database import _hash_password, _verify_password


# Signs nothing that is ever accepted: tokens are rejected until an admin account
# exists. It only keeps the signing key unguessable in that window.
_UNCONFIGURED_SECRET = secrets.token_hex(32)


class CredentialsNotSaved(RuntimeError):
    """The new admin credentials could not be written to config.json."""


def auth_secret() -> str:
    if not settings.auth_configured:
        return _UNCONFIGURED_SECRET
    secret_material = settings.auth_password_hash or settings.auth_pass
    return f"{settings.auth_user}:{secret_material}"


def verify_auth_credentials(username: str, password: str) -> bool:
    if not settings.auth_configured:
        return False
    if not hmac.compare_digest(username or "", settings.auth_user or ""):
        return False
    if settings.auth_password_hash:
        valid, upgraded = _verify_password(password or "", settings.auth_password_hash)
        if valid and upgraded:
            settings.auth_password_hash = upgraded
            settings.auth_pass = ""
            settings.save_config()
        return valid
    return hmac.compare_digest(password or "", settings.auth_pass or "")


def store_auth_credentials(username: str, password: str) -> None:
    previous = (settings.auth_user, settings.auth_pass, settings.auth_password_hash)
    settings.auth_user = username
    settings.auth_pass = ""
    settings.auth_password_hash = _hash_password(password)
    if not settings.save_config():
        settings.auth_user, settings.auth_pass, settings.auth_password_hash = previous
        raise CredentialsNotSaved("无法写入配置文件，账号未保存。请检查数据目录的权限和剩余空间。")


def valid_new_auth_credentials(username: str, password: str) -> tuple[bool, str]:
    if not (username or "").strip():
        return False, "username required"
    if len(password or "") < 8:
        return False, "password must be at least 8 characters"
    return True, ""
