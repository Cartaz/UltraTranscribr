#!/usr/bin/env bash
# UltraTranscribr installer for CachyOS/Arch + Intel SYCL/XPU.
set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${ULTRATRANSCRIBR_INSTALL_DIR:-$HOME/Programmi/UltraTranscribr}"
VENV="$INSTALL_DIR/.venv"
CACHE="$ROOT/.cache"
CRISPASR_DIR="$CACHE/CrispASR"
# CrispASR (motore ggml con Cohere Transcribe 2) validato su Arc (SYCL, oneAPI 2026.0).
# Aggiornarlo solo dopo il collaudo di Dettatura, Live, File e Riunioni sull'hardware.
CRISPASR_DEFAULT_REF="54f973f9df62128a8363cc9e386e20f76be90320"
CRISPASR_REF="${ULTRATRANSCRIBR_CRISPASR_REF:-$CRISPASR_DEFAULT_REF}"
ONEAPI="/opt/intel/oneapi"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="${ULTRATRANSCRIBR_BIN_DIR:-$HOME/.local/bin}"
INSTALLED_BIN="$INSTALL_DIR/ultratranscribr"
BIN_SYMLINK="$BIN_DIR/ultratranscribr"
RUST_ONLY="${ULTRATRANSCRIBR_RUST_ONLY:-0}"
REQ_MARKER="$VENV/.ultratranscribr-requirements.sha256"
BUILD_MARKER="$VENV/.ultratranscribr-crispasr-build.sha256"
CRISPASR_REVISION_MARKER="$VENV/.ultratranscribr-crispasr-revision"
FORCE_REBUILD="${ULTRATRANSCRIBR_FORCE_REBUILD:-0}"
TORCH_VERSION="2.9.1"
TORCHAUDIO_VERSION="2.9.1"
TORCHCODEC_VERSION="0.9.1"
PYTORCH_XPU_INDEX="https://download.pytorch.org/whl/xpu"
PYTORCH_CPU_INDEX="https://download.pytorch.org/whl/cpu"
CRISPASR_REVISION=""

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
    printf '%s\n' 'GGML_SYCL=ON|GGML_SYCL_F16=ON|Release|icx|icpx|crispasr-cli'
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

meeting_dependencies_ok() {
  # Checks the installed versions without loading weights or touching the GPU.
  (cd "$ROOT" && "$VENV/bin/python" -c \
    'from core.meeting_models import MeetingModelManager; MeetingModelManager().dependencies()')
}

install_python_dependencies() {
  local key
  key="$(requirements_key)"
  if [[ -f "$REQ_MARKER" ]] \
     && [[ "$(cat "$REQ_MARKER")" == "$key" ]] \
     && requirements_imports_ok \
     && meeting_dependencies_ok >/dev/null 2>&1; then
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
  meeting_dependencies_ok || die "Verifica componenti riunioni fallita"
  key="$(requirements_key)"
  printf '%s\n' "$key" > "$REQ_MARKER"
}

# The application builds the isolated oneAPI environment of the CrispASR server.
run_app_command() {
  env -u LD_LIBRARY_PATH ULTRATRANSCRIBR_ROOT="$INSTALL_DIR" "$INSTALLED_BIN" "$@"
}

verify_installed_asr() {
  run_app_command --check-asr
}

# Earlier engines: whisper.cpp (Whisper) and parakeet. Their models stay in the cache.
remove_legacy_runtimes() {
  rm -f \
    "$VENV/bin/whisper-server" \
    "$VENV/bin/parakeet-cli" \
    "$VENV/bin/parakeet-quantize" \
    "$VENV/lib"/libwhisper.so* \
    "$VENV/lib"/libparakeet.so* \
    "$VENV/.ultratranscribr-whisper-build.sha256" \
    "$VENV/.ultratranscribr-whisper-revision" \
    2>/dev/null || true
}

crispasr_build_is_current() {
  local key="$1"
  local revision="$2"
  [[ "$FORCE_REBUILD" != "1" ]] || return 1
  [[ -x "$VENV/bin/crispasr" ]] || return 1
  [[ -f "$BUILD_MARKER" ]] || return 1
  [[ -f "$CRISPASR_REVISION_MARKER" ]] || return 1
  [[ "$(cat "$BUILD_MARKER")" == "$key" ]] || return 1
  [[ "$(cat "$CRISPASR_REVISION_MARKER")" == "$revision" ]] || return 1
  compgen -G "$VENV/lib/libggml-sycl.so*" >/dev/null || return 1
  verify_installed_asr >/dev/null 2>&1 || return 1
  return 0
}

prepare_crispasr_source() {
  mkdir -p "$CACHE"
  if [[ ! -d "$CRISPASR_DIR/.git" ]]; then
    rm -rf "$CRISPASR_DIR"
    git clone --filter=blob:none --no-checkout https://github.com/CrispStrobe/CrispASR.git "$CRISPASR_DIR" \
      || die "Clone CrispASR fallito"
  fi

  log "Risolvo CrispASR ref '$CRISPASR_REF'..."
  git -C "$CRISPASR_DIR" fetch --force --depth 1 origin "$CRISPASR_REF" \
    || die "Impossibile scaricare CrispASR ref '$CRISPASR_REF'"

  CRISPASR_REVISION="$(git -C "$CRISPASR_DIR" rev-parse 'FETCH_HEAD^{commit}' 2>/dev/null)" \
    || die "Impossibile risolvere CrispASR ref '$CRISPASR_REF' a un commit"
  [[ -n "$CRISPASR_REVISION" ]] || die "Revisione CrispASR vuota"

  git -C "$CRISPASR_DIR" checkout --detach --force "$CRISPASR_REVISION" \
    || die "Checkout CrispASR $CRISPASR_REVISION fallito"
  # ggml carries the SYCL backend; c2pa-audio is linked by the command-line program.
  git -C "$CRISPASR_DIR" submodule update --init --force --depth 1 ggml third_party/c2pa-audio \
    || die "Sottomoduli CrispASR non scaricati"
  log "CrispASR: $CRISPASR_REF -> $CRISPASR_REVISION"
}

verify_built_crispasr_runtime() {
  local server="$CRISPASR_DIR/build/bin/crispasr"
  [[ -x "$server" ]] || die "Programma CrispASR mancante: $server"
  "$server" --help >/dev/null 2>&1 \
    || die "Programma CrispASR non avviabile: $server"
  ldd "$server" 2>/dev/null | grep -Eq 'libggml-sycl|libsycl' \
    || die "Programma CrispASR senza linkage SYCL: $server"
}

package_crispasr_runtime() {
  local build="$CRISPASR_DIR/build"
  local server="$build/bin/crispasr"
  [[ -x "$server" ]] || die "crispasr non trovato nella build"

  install -Dm755 "$server" "$VENV/bin/crispasr"
  mkdir -p "$VENV/lib"
  rm -f \
    "$VENV/lib"/libggml*.so* \
    "$VENV/lib"/libcrispasr.so* \
    2>/dev/null || true

  local copied=0
  while IFS= read -r -d '' library; do
    cp -a "$library" "$VENV/lib/"
    copied=1
  done < <(
    find "$build" -path '*/CMakeFiles' -prune -o \
      \( -name 'libggml*.so*' -o -name 'libcrispasr.so*' \) \
      \( -type f -o -type l \) -print0
  )
  [[ "$copied" == "1" ]] || die "Librerie CrispASR non trovate nella build"
  compgen -G "$VENV/lib/libggml-sycl.so*" >/dev/null \
    || die "libggml-sycl non installata"
}

build_crispasr_runtime() {
  local key="$1"
  local revision="$2"
  if crispasr_build_is_current "$key" "$revision"; then
    log "CrispASR/SYCL invariato: salto configurazione e build."
    return
  fi

  local installed_revision=""
  local installed_key=""
  if [[ -f "$CRISPASR_REVISION_MARKER" ]]; then
    installed_revision="$(cat "$CRISPASR_REVISION_MARKER")"
  fi
  if [[ -f "$BUILD_MARKER" ]]; then
    installed_key="$(cat "$BUILD_MARKER")"
  fi

  if [[ "$FORCE_REBUILD" == "1" \
        || "$installed_revision" != "$revision" \
        || "$installed_key" != "$key" ]]; then
    log "Pulizia build CrispASR: revisione o configurazione da aggiornare."
    rm -rf "$CRISPASR_DIR/build"
  fi

  log "Build CrispASR SYCL richiesta."
  cmake -S "$CRISPASR_DIR" -B "$CRISPASR_DIR/build" \
    -DGGML_SYCL=ON \
    -DGGML_SYCL_F16=ON \
    -DCRISPASR_BUILD_TESTS=OFF \
    -DCRISPASR_BUILD_EXAMPLES=ON \
    -DCRISPASR_BUILD_SERVER=ON \
    -DCMAKE_C_COMPILER=icx \
    -DCMAKE_CXX_COMPILER=icpx \
    -DCMAKE_BUILD_TYPE=Release \
    || die "Configurazione CMake fallita"
  cmake --build "$CRISPASR_DIR/build" \
    --target crispasr-cli \
    --config Release -j"$(nproc)" \
    || die "Build CrispASR fallita"

  verify_built_crispasr_runtime
  package_crispasr_runtime
  if ! verify_installed_asr; then
    die "CrispASR SYCL non eseguibile con il runtime oneAPI corrente"
  fi
  printf '%s\n' "$key" > "$BUILD_MARKER"
  printf '%s\n' "$revision" > "$CRISPASR_REVISION_MARKER"
}

build_crispasr_stack() (
  # oneAPI is scoped to this subshell. The Python/PyTorch process must not
  # inherit its LD_LIBRARY_PATH because PyTorch XPU ships its own Intel runtime.
  set +u
  # shellcheck disable=SC1091
  source "$ONEAPI/setvars.sh" >/dev/null 2>&1 \
    || die "Inizializzazione Intel oneAPI fallita"
  set -u
  command -v icx >/dev/null || die "icx non disponibile dopo setvars.sh"
  command -v icpx >/dev/null || die "icpx non disponibile dopo setvars.sh"

  prepare_crispasr_source
  local key
  key="$(build_key "$CRISPASR_REVISION")"
  build_crispasr_runtime "$key" "$CRISPASR_REVISION"
)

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
    rm -f "$INSTALL_DIR/requirements-qwen.txt"
    cp -a "$ROOT/core" "$INSTALL_DIR/core"
    cp -a "$ROOT/config" "$INSTALL_DIR/config"
    cp -a "$ROOT/assets" "$INSTALL_DIR/assets"
    install -Dm644 "$ROOT/requirements.txt" "$INSTALL_DIR/requirements.txt"
    install -Dm644 "$ROOT/requirements-xpu.txt" "$INSTALL_DIR/requirements-xpu.txt"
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

main() {
  echo "=== UltraTranscribr (Rust) / Intel SYCL + PyTorch XPU ==="

  command -v ffmpeg >/dev/null || die "ffmpeg non trovato"
  command -v ffprobe >/dev/null || die "ffprobe non trovato"
  command -v sha256sum >/dev/null || die "sha256sum non trovato"

  if [[ "$RUST_ONLY" != "1" ]]; then
    local py
    py="$(find_python)" || die "Python 3.12+ non trovato"
    [[ -f "$ONEAPI/setvars.sh" ]] || die "Intel oneAPI non trovato in $ONEAPI"
    command -v git >/dev/null || die "git non trovato"
    command -v cmake >/dev/null || die "cmake non trovato"
    command -v ldd >/dev/null || die "ldd non trovato"
  fi

  build_and_install_rust

  if [[ "$RUST_ONLY" != "1" ]]; then
    if [[ ! -x "$VENV/bin/python" ]] || ! "$VENV/bin/python" -V >/dev/null 2>&1; then
      log "Creo ambiente virtuale Python per worker XPU (Community-1/Demucs) e CrispASR."
      rm -rf "$VENV"
      "$py" -m venv "$VENV"
    fi

    install_python_dependencies
    remove_legacy_runtimes
    build_crispasr_stack
    run_app_command --prepare-models || die "Download dei modelli Cohere Transcribe 2 fallito"
    run_app_command --check || die "Self-check finale fallito. Consulta il report sopra."
  fi

  install_desktop_integration

  echo "Installazione completata."
  echo "Avvio: $INSTALLED_BIN"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
