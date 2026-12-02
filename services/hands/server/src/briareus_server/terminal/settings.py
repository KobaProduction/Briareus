from __future__ import annotations

from pathlib import Path

from briareus_server_mount import ServerMountSettings
from pydantic import Field, field_validator


class TerminalSettings(ServerMountSettings):
    home: Path = Field(
        Path("/home/agent"),
        validation_alias="TERMINAL_HOME",
    )
    cache_root: Path | None = Field(None, validation_alias="TERMINAL_CACHE_ROOT")
    shell: str = Field("/bin/bash", validation_alias="TERMINAL_SHELL")
    path: str = Field(
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        validation_alias="TERMINAL_PATH",
    )
    lang: str = Field("C.UTF-8", validation_alias="TERMINAL_LANG")
    term: str = Field("xterm-256color", validation_alias="TERMINAL_TERM")
    max_exec_output_bytes: int = Field(
        2 * 1024 * 1024,
        ge=1024,
        le=64 * 1024 * 1024,
        validation_alias="TERMINAL_MAX_EXEC_OUTPUT_BYTES",
    )
    max_job_read_bytes: int = Field(
        1024 * 1024,
        ge=1024,
        le=16 * 1024 * 1024,
        validation_alias="TERMINAL_MAX_JOB_READ_BYTES",
    )
    max_job_log_bytes: int = Field(
        256 * 1024 * 1024,
        ge=1024 * 1024,
        le=8 * 1024 * 1024 * 1024,
        validation_alias="TERMINAL_MAX_JOB_LOG_BYTES",
    )
    auto_cleanup_enabled: bool = Field(True, validation_alias="TERMINAL_AUTO_CLEANUP_ENABLED")
    cleanup_interval_seconds: int = Field(
        3600, ge=10, le=86400, validation_alias="TERMINAL_CLEANUP_INTERVAL_SECONDS"
    )
    job_retention_hours: int = Field(
        168, ge=24, le=87600, validation_alias="TERMINAL_JOB_RETENTION_HOURS"
    )
    cleanup_batch_size: int = Field(
        1000, ge=1, le=10000, validation_alias="TERMINAL_CLEANUP_BATCH_SIZE"
    )

    @field_validator("home", "cache_root")
    @classmethod
    def _absolute_terminal_path(cls, value: Path | None) -> Path | None:
        if value is None:
            return None
        if not value.is_absolute():
            raise ValueError("terminal paths must be absolute")
        return value.resolve(strict=False)

    @field_validator("shell", "path", "lang", "term", mode="before")
    @classmethod
    def _strip_terminal_strings(cls, value: object) -> object:
        return value.strip() if isinstance(value, str) else value
