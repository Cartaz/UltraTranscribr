#!/usr/bin/env bash
# UltraTranscribr installer for CachyOS/Arch + Intel SYCL/XPU.
set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${ULTRATRANSCRIBR_INSTALL_DIR:-$HOME/Programmi/UltraTranscribr}"
VENV="$INSTALL_DIR/.venv"
CACHE="$ROOT/.cache"
WCPP="$CACHE/whisper.cpp"
# Revisione whisper.cpp validata su Arc (SYCL, oneAPI 2026.0) con la patch dei
# tempi VAD. Aggiornarla solo dopo il collaudo Live/File sull'hardware.
WHISPER_DEFAULT_REF="284029c07012d2000941a08d38a31ffb71f4734e"
WHISPER_REF="${ULTRATRANSCRIBR_WHISPER_REF:-$WHISPER_DEFAULT_REF}"
ONEAPI="/opt/intel/oneapi"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="${ULTRATRANSCRIBR_BIN_DIR:-$HOME/.local/bin}"
INSTALLED_BIN="$INSTALL_DIR/ultratranscribr"
BIN_SYMLINK="$BIN_DIR/ultratranscribr"
RUST_ONLY="${ULTRATRANSCRIBR_RUST_ONLY:-0}"
REQ_MARKER="$VENV/.ultratranscribr-requirements.sha256"
BUILD_MARKER="$VENV/.ultratranscribr-whisper-build.sha256"
WHISPER_REVISION_MARKER="$VENV/.ultratranscribr-whisper-revision"
FORCE_REBUILD="${ULTRATRANSCRIBR_FORCE_REBUILD:-0}"
# ULTRATRANSCRIBR_ENGLISH is the old name of the same switch.
INSTALL_QWEN="${ULTRATRANSCRIBR_QWEN:-${ULTRATRANSCRIBR_ENGLISH:-1}}"
TORCH_VERSION="2.9.1"
TORCHAUDIO_VERSION="2.9.1"
TORCHCODEC_VERSION="0.9.1"
PYTORCH_XPU_INDEX="https://download.pytorch.org/whl/xpu"
PYTORCH_CPU_INDEX="https://download.pytorch.org/whl/cpu"
WHISPER_REVISION=""

log() { printf '[UltraTranscribr] %s\n' "$*"; }
die() { printf 'ERRORE: %s\n' "$*" >&2; exit 1; }

find_python() {
  local candidate
  for candidate in python3.13 python3.12 python3; do
    command -v "$candidate" >/dev/null 2>&1 || continue
    if "$candidate" - <<'PY' >/dev/null 2>&1
import sys
raise SystemExit(0 if sys.version_info >= (3, 12) else 1)
PY
    then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

_requirements_imports_probe() {
  "$VENV/bin/python" - <<PY
from importlib.metadata import version

import demucs_infer
import huggingface_hub
import numpy
import pyannote.audio
import soundfile
import torch
import torchaudio

assert version("torch").split("+")[0] == "$TORCH_VERSION"
assert version("torchaudio").split("+")[0] == "$TORCHAUDIO_VERSION"
assert version("torchcodec").split("+")[0] == "$TORCHCODEC_VERSION"
assert "+xpu" in torch.__version__, torch.__version__
PY
}

requirements_imports_ok() {
  if [[ "${1:-quiet}" == "verbose" ]]; then
    _requirements_imports_probe
  else
    _requirements_imports_probe >/dev/null 2>&1
  fi
}

requirements_key() {
  {
    "$VENV/bin/python" --version 2>&1
    printf '%s\n' "$TORCH_VERSION" "$TORCHAUDIO_VERSION" "$TORCHCODEC_VERSION"
    sha256sum "$ROOT/requirements.txt" "$ROOT/requirements-xpu.txt"
  } | sha256sum | awk '{print $1}'
}

build_key() {
  local revision="$1"
  {
    printf '%s\n' "$revision"
    sha256sum "$ROOT/patches/whisper-vad-word-timestamps.patch"
    printf '%s\n' 'GGML_SYCL=ON|Release|icx|icpx|whisper-server'
    icx --version | head -1
    icpx --version | head -1
    cmake --version | head -1
  } | sha256sum | awk '{print $1}'
}

# Every later pip step must keep the XPU wheels: otherwise a transitive
# requirement (e.g. pytorch-metric-learning>=3.0.4 wanting torch>=2.14) makes
# pip replace them with the CUDA build from PyPI.
write_torch_constraints() {
  TORCH_CONSTRAINTS="$VENV/.ultratranscribr-torch-constraints.txt"
  printf '%s\n' \
    "torch==$TORCH_VERSION" \
    "torchaudio==$TORCHAUDIO_VERSION" \
    "torchcodec==$TORCHCODEC_VERSION" > "$TORCH_CONSTRAINTS"
}

install_qwen_dependencies() {
  [[ "$INSTALL_QWEN" == "1" ]] || return 0
  log "Preparazione componenti per il motore delle riunioni..."
  write_torch_constraints
  "$VENV/bin/pip" install -c "$TORCH_CONSTRAINTS" -r "$ROOT/requirements-qwen.txt"
  # Check the optional stack without loading weights or starting GPU inference.
  (cd "$ROOT" && "$VENV/bin/python" - <<'PY'
from core.qwen_models import QwenModelManager
QwenModelManager().dependencies()
PY
  ) || die "Verifica componenti riunioni fallita"
}

install_python_dependencies() {
  local key
  key="$(requirements_key)"
  if [[ -f "$REQ_MARKER" ]] \
     && [[ "$(cat "$REQ_MARKER")" == "$key" ]] \
     && requirements_imports_ok; then
    log "Dipendenze Python/XPU invariate: salto pip install."
    return
  fi

  log "Installazione/aggiornamento dipendenze Python..."
  "$VENV/bin/python" -m pip install --upgrade pip
  "$VENV/bin/pip" install -r "$ROOT/requirements.txt"

  log "Installazione PyTorch Intel XPU $TORCH_VERSION..."
  "$VENV/bin/pip" install --index-url "$PYTORCH_XPU_INDEX" \
    "torch==$TORCH_VERSION" "torchaudio==$TORCHAUDIO_VERSION"

  # pyannote.audio declares TorchCodec, but UltraTranscribr passes already-decoded
  # waveforms to the diarizer. The CPU codec wheel satisfies dependency metadata
  # without introducing a second GPU media stack; it is not imported by our runtime.
  "$VENV/bin/pip" install --no-deps --index-url "$PYTORCH_CPU_INDEX" \
    "torchcodec==$TORCHCODEC_VERSION"

  log "Installazione diarizzazione Community-1 e Demucs..."
  write_torch_constraints
  "$VENV/bin/pip" install -c "$TORCH_CONSTRAINTS" -r "$ROOT/requirements-xpu.txt"

  requirements_imports_ok verbose \
    || die "Verifica dipendenze PyTorch XPU/pyannote/Demucs fallita"
  key="$(requirements_key)"
  printf '%s\n' "$key" > "$REQ_MARKER"
}

verify_installed_sycl_binary() {
  local binary="$1"
  cd "$ROOT"
  env -u LD_LIBRARY_PATH "$VENV/bin/python" - "$binary" <<'PY'
import sys
from pathlib import Path

from core.whisper_gpu_detect import verify_sycl_binary

binary = sys.argv[1]
raise SystemExit(0 if verify_sycl_binary(binary, Path.cwd()) else 1)
PY
}

verify_installed_whisper() {
  verify_installed_sycl_binary "$VENV/bin/whisper-server"
}

remove_legacy_parakeet_runtime() {
  rm -f \
    "$VENV/bin/parakeet-cli" \
    "$VENV/bin/parakeet-quantize" \
    "$VENV/lib"/libparakeet.so* \
    2>/dev/null || true
}

whisper_build_is_current() {
  local key="$1"
  local revision="$2"
  [[ "$FORCE_REBUILD" != "1" ]] || return 1
  [[ -x "$VENV/bin/whisper-server" ]] || return 1
  [[ -f "$BUILD_MARKER" ]] || return 1
  [[ -f "$WHISPER_REVISION_MARKER" ]] || return 1
  [[ "$(cat "$BUILD_MARKER")" == "$key" ]] || return 1
  [[ "$(cat "$WHISPER_REVISION_MARKER")" == "$revision" ]] || return 1
  compgen -G "$VENV/lib/libggml-sycl.so*" >/dev/null || return 1
  verify_installed_whisper >/dev/null 2>&1 || return 1
  return 0
}

prepare_whisper_source() {
  mkdir -p "$CACHE"
  if [[ ! -d "$WCPP/.git" ]]; then
    rm -rf "$WCPP"
    git clone --filter=blob:none --no-checkout https://github.com/ggml-org/whisper.cpp.git "$WCPP" \
      || die "Clone whisper.cpp fallito"
  fi

  log "Risolvo whisper.cpp ref '$WHISPER_REF'..."
  git -C "$WCPP" fetch --force --depth 1 origin "$WHISPER_REF" \
    || die "Impossibile scaricare whisper.cpp ref '$WHISPER_REF'"

  WHISPER_REVISION="$(git -C "$WCPP" rev-parse 'FETCH_HEAD^{commit}' 2>/dev/null)" \
    || die "Impossibile risolvere whisper.cpp ref '$WHISPER_REF' a un commit"
  [[ -n "$WHISPER_REVISION" ]] || die "Revisione whisper.cpp vuota"

  git -C "$WCPP" checkout --detach --force "$WHISPER_REVISION" \
    || die "Checkout whisper.cpp $WHISPER_REVISION fallito"
  git -C "$WCPP" apply --check "$ROOT/patches/whisper-vad-word-timestamps.patch" \
    || die "La correzione dei tempi non è compatibile con questa revisione whisper.cpp"
  git -C "$WCPP" apply "$ROOT/patches/whisper-vad-word-timestamps.patch" \
    || die "Applicazione della correzione dei tempi fallita"
  log "whisper.cpp: $WHISPER_REF -> $WHISPER_REVISION"
}

verify_built_whisper_runtime() {
  local server="$WCPP/build/bin/whisper-server"
  [[ -x "$server" ]] || die "Binary whisper.cpp mancante: $server"
  LD_LIBRARY_PATH="$WCPP/build/bin:${LD_LIBRARY_PATH:-}" "$server" --help >/dev/null 2>&1 \
    || die "Binary whisper.cpp non avviabile: $server"
  ldd "$server" 2>/dev/null | grep -Eq 'libggml-sycl|libsycl' \
    || die "Binary whisper.cpp senza linkage SYCL: $server"
}

package_whisper_runtime() {
  local build_bin="$WCPP/build/bin"
  local server="$build_bin/whisper-server"
  [[ -x "$server" ]] || die "whisper-server non trovato nella build"

  install -Dm755 "$server" "$VENV/bin/whisper-server"
  mkdir -p "$VENV/lib"
  rm -f \
    "$VENV/lib"/libggml*.so* \
    "$VENV/lib"/libwhisper.so* \
    "$VENV/lib"/libparakeet.so* \
    2>/dev/null || true

  local copied=0
  while IFS= read -r -d '' library; do
    cp -a "$library" "$VENV/lib/"
    copied=1
  done < <(
    find "$build_bin" -maxdepth 1 \
      \( -name 'libggml*.so*' -o -name 'libwhisper.so*' \) \
      \( -type f -o -type l \) -print0
  )
  [[ "$copied" == "1" ]] || die "Librerie whisper.cpp non trovate nella build"
  compgen -G "$VENV/lib/libggml-sycl.so*" >/dev/null \
    || die "libggml-sycl non installata"
}

build_whisper_runtime() {
  local key="$1"
  local revision="$2"
  if whisper_build_is_current "$key" "$revision"; then
    log "whisper.cpp/SYCL invariato: salto configurazione e build."
    return
  fi

  local installed_revision=""
  local installed_key=""
  if [[ -f "$WHISPER_REVISION_MARKER" ]]; then
    installed_revision="$(cat "$WHISPER_REVISION_MARKER")"
  fi
  if [[ -f "$BUILD_MARKER" ]]; then
    installed_key="$(cat "$BUILD_MARKER")"
  fi

  if [[ "$FORCE_REBUILD" == "1" \
        || "$installed_revision" != "$revision" \
        || "$installed_key" != "$key" ]]; then
    log "Pulizia build whisper.cpp: revisione o configurazione da aggiornare."
    rm -rf "$WCPP/build"
  fi

  log "Build whisper.cpp SYCL richiesta."
  cmake -S "$WCPP" -B "$WCPP/build" \
    -DGGML_SYCL=ON \
    -DWHISPER_BUILD_TESTS=OFF \
    -DWHISPER_BUILD_EXAMPLES=ON \
    -DWHISPER_BUILD_SERVER=ON \
    -DCMAKE_C_COMPILER=icx \
    -DCMAKE_CXX_COMPILER=icpx \
    -DCMAKE_BUILD_TYPE=Release \
    || die "Configurazione CMake fallita"
  cmake --build "$WCPP/build" \
    --target whisper-server \
    --config Release -j"$(nproc)" \
    || die "Build whisper.cpp fallita"

  verify_built_whisper_runtime
  package_whisper_runtime
  if ! verify_installed_whisper; then
    die "whisper-server SYCL non eseguibile con il runtime oneAPI corrente"
  fi
  printf '%s\n' "$key" > "$BUILD_MARKER"
  printf '%s\n' "$revision" > "$WHISPER_REVISION_MARKER"
}

build_whisper_stack() (
  # oneAPI is scoped to this subshell. The Python/PyTorch process must not
  # inherit its LD_LIBRARY_PATH because PyTorch XPU ships its own Intel runtime.
  set +u
  # shellcheck disable=SC1091
  source "$ONEAPI/setvars.sh" >/dev/null 2>&1 \
    || die "Inizializzazione Intel oneAPI fallita"
  set -u
  command -v icx >/dev/null || die "icx non disponibile dopo setvars.sh"
  command -v icpx >/dev/null || die "icpx non disponibile dopo setvars.sh"

  prepare_whisper_source
  local key
  key="$(build_key "$WHISPER_REVISION")"
  build_whisper_runtime "$key" "$WHISPER_REVISION"
)

ensure_default_models() {
  cd "$ROOT"
  "$VENV/bin/python" - <<'PY'
from config.constants import ProcessDefaults
from core.whisper_models import WhisperModelManager

manager = WhisperModelManager()
print("ASR:", manager.get_model_path(ProcessDefaults.MODEL_SIZE))
print("VAD:", manager.get_vad_model_path())
PY
}

build_and_install_rust() {
  export PATH="$HOME/.cargo/bin:$PATH"
  command -v cargo >/dev/null 2>&1 || die "cargo (Rust toolchain) non trovato"
  log "Compilazione binaria Rust (release --locked)..."
  (cd "$ROOT" && cargo build --release --locked) \
    || die "Build Rust ultratranscribr fallita"
  mkdir -p "$INSTALL_DIR" "$BIN_DIR"
  install -Dm755 "$ROOT/target/release/ultratranscribr" "$INSTALLED_BIN"
  ln -sfn "$INSTALLED_BIN" "$BIN_SYMLINK"

  # Sync minimal XPU worker scripts & assets into INSTALL_DIR when installing out-of-tree
  if [[ "$(realpath "$ROOT")" != "$(realpath "$INSTALL_DIR")" ]]; then
    rm -rf "$INSTALL_DIR/core" "$INSTALL_DIR/config" "$INSTALL_DIR/assets" "$INSTALL_DIR/patches"
    cp -a "$ROOT/core" "$INSTALL_DIR/core"
    cp -a "$ROOT/config" "$INSTALL_DIR/config"
    cp -a "$ROOT/assets" "$INSTALL_DIR/assets"
    cp -a "$ROOT/patches" "$INSTALL_DIR/patches"
    install -Dm644 "$ROOT/requirements.txt" "$INSTALL_DIR/requirements.txt"
    install -Dm644 "$ROOT/requirements-xpu.txt" "$INSTALL_DIR/requirements-xpu.txt"
    install -Dm644 "$ROOT/requirements-qwen.txt" "$INSTALL_DIR/requirements-qwen.txt"
  fi
  log "Installato binario: $INSTALLED_BIN (symlink: $BIN_SYMLINK)"
}

install_desktop_integration() {
  local applications_dir="$DATA_HOME/applications"
  local icon_root="$DATA_HOME/icons/hicolor"
  local icon_source="$ROOT/assets/icons/ultratranscribr.svg"

  [[ -f "$icon_source" ]] || die "Icona desktop mancante: $icon_source"
  install -Dm644 "$icon_source" "$icon_root/scalable/apps/ultratranscribr.svg"
  install -Dm644 "$icon_source" "$icon_root/scalable/status/ultratranscribr.svg"

  mkdir -p "$applications_dir"
  cat > "$applications_dir/com.ultratranscribr.app.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=UltraTranscribr
Comment=Trascrizione audio nativa Rust accelerata Intel SYCL/XPU
Exec=$INSTALLED_BIN
Path=$INSTALL_DIR
Icon=ultratranscribr
StartupWMClass=com.ultratranscribr.app
Terminal=false
Categories=AudioVideo;Audio;Utility;
StartupNotify=true
EOF

  if command -v update-desktop-database >/dev/null 2>&1; then
    if ! update-desktop-database "$applications_dir" >/dev/null 2>&1; then
      log "AVVISO: aggiornamento database .desktop non riuscito; il file è comunque installato."
    fi
  fi

  if command -v kbuildsycoca6 >/dev/null 2>&1; then
    if ! kbuildsycoca6 --noincremental >/dev/null 2>&1; then
      log "AVVISO: refresh cache KDE non riuscito; Plasma lo aggiornerà automaticamente."
    fi
  fi
}

run_environment_check() {
  cd "$ROOT"
  # PyTorch XPU must resolve its wheel-provided Intel runtime. The environment
  # checker launches whisper-server separately with the isolated oneAPI env.
  env -u LD_LIBRARY_PATH \
    ONEAPI_DEVICE_SELECTOR="level_zero:0" \
    "$VENV/bin/python" -m core.environment_check \
    || die "Self-check finale fallito. Consulta il report sopra."
}

main() {
  echo "=== UltraTranscribr (Rust) / Intel SYCL + PyTorch XPU ==="

  command -v ffmpeg >/dev/null || die "ffmpeg non trovato"
  command -v sha256sum >/dev/null || die "sha256sum non trovato"

  build_and_install_rust
  install_desktop_integration
  chmod +x "$ROOT/install.sh"

  if [[ "$RUST_ONLY" != "1" ]]; then
    local py
    py="$(find_python)" || die "Python 3.12+ non trovato"
    [[ -f "$ONEAPI/setvars.sh" ]] || die "Intel oneAPI non trovato in $ONEAPI"
    command -v git >/dev/null || die "git non trovato"
    command -v cmake >/dev/null || die "cmake non trovato"
    command -v ldd >/dev/null || die "ldd non trovato"

    if [[ ! -x "$VENV/bin/python" ]] || ! "$VENV/bin/python" -V >/dev/null 2>&1; then
      log "Creo ambiente virtuale Python per worker XPU (Qwen/Community-1/Demucs) e whisper-server."
      rm -rf "$VENV"
      "$py" -m venv "$VENV"
    fi

    install_python_dependencies
    install_qwen_dependencies
    remove_legacy_parakeet_runtime
    build_whisper_stack
    ensure_default_models
    run_environment_check
  fi

  echo "Installazione completata."
  echo "Avvio: $INSTALLED_BIN"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
