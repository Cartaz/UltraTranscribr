"""Errors of the XPU worker."""
from __future__ import annotations


class GPUNotAvailableError(Exception):
    """The Intel GPU or its PyTorch XPU runtime cannot be used."""

    def __init__(self, message: str, detail: str = "") -> None:
        self.message = message
        self.detail = detail
        super().__init__(message)

    def __str__(self) -> str:
        return f"{self.message}\n{self.detail}" if self.detail else self.message
