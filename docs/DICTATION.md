# System-wide Dictation

UltraTranscribr has a dedicated low-latency Dictation workflow for Linux desktops. It is intentionally separate from normal Live transcription: Live keeps its longer, loss-resistant segmentation while Dictation uses a rolling microphone window tuned for interactive text entry.

## Runtime architecture

The canonical flow is:

```text
XDG GlobalShortcuts (ut-infra/portal_dictation.rs, PortalHub)
  -> DictationActivation (ut-core, push-to-talk / toggle)
  -> AppController::start_dictation (ut-infra/controller/dictation.rs)
  -> microphone capture, 16 kHz
  -> rolling window + AsrBackend: CrispASR, Cohere Transcribe 2 Nano (INTERACTIVE priority)
  -> StablePrefixCommitter (ut-core/dictation_stability.rs)
  -> TextInjector (ut-infra/portal_dictation.rs)
  -> Klipper clipboard + XDG RemoteDesktop Shift+Insert
  -> currently focused field
```

`ut-infra` owns activation, capture, inference, stability and text insertion; `ut-ui` only shows the overlay and forwards events.

## Activation modes

- `push_to_talk` (default): press and hold the registered global shortcut; release to finalize.
- `toggle`: first activation starts Dictation and the next activation stops it.

UltraTranscribr proposes `Meta+H` (`LOGO+h`) as the preferred trigger. The actual shortcut binding is owned by the desktop through `org.freedesktop.portal.GlobalShortcuts`; UltraTranscribr does not use `xdotool`, `pynput` or X11-only global hooks.

## Insertion modes

In `push_to_talk` the final text is always inserted once, after the shortcut is released: while its keys are held, a synthetic `Shift+Insert` reaches the target with Meta still applied and pastes nothing. `live` applies to `toggle`.

- `live` (default): words are inserted only after the stable-prefix algorithm has observed them consistently across consecutive hypotheses. The revisable tail is shown in the transient overlay as a preview and is not injected yet.
- `final`: no text is inserted during speech; the final committed transcript is pasted once Dictation drains. This is the safer mode for applications where progressive insertion is undesirable.

## Low-latency profile

Initial defaults are deliberately isolated from normal Live:

- the microphone is open from the activation, while a cold engine is still loading: what is said meanwhile is transcribed as soon as the engine is ready, even if the dictation has already ended (a load is cancelled if the dictation ends in silence; with a model still to download, listening starts when the engine is ready);
- microphone capture chunk: 250 ms;
- inference step: at least 750 ms of new audio; each request takes every chunk queued while the previous one ran (up to one window), so the queue never grows while speaking;
- growing window: from the first word; from 25 s it is committed up to the last segment boundary (from the request's own timestamps, which follow the VAD pauses) and restarted with the rest, or closed whole at 29 s if no boundary was found;
- requests run only when the audio added since the previous one contains speech (two 100 ms frames above the silence threshold);
- minimum audio before inference: 1 s;
- request timeout: 60 s;
- no prompt: Cohere Transcribe 2 takes no context text, and the current segment is re-transcribed each time.

These values are benchmark starting points, not universal optimums. Use the validation tools before changing them globally.

## Model

Dictation uses **Cohere Transcribe 2 Nano**, loaded when the program starts (Settings → advanced → **Nano sempre pronto**) and again a few seconds after Live, File and Meetings end, since those replace it with the 2B model. Dictation never restarts the engine: started while the 2B model is loaded, it uses the 2B model. On FLEURS it, Nano answers 3 s of speech in about 0.3 s and 12 s in about 1 s on the Arc iGPU.

## Shared inference scheduling

All transcription requests are scheduled by one backend owner:

1. `INTERACTIVE` — Dictation;
2. `LIVE` — normal Live/meeting work;
3. `BATCH` — file transcription.

An active inference is never preempted. Waiting work ages upward after 30 seconds per priority level, preventing file work from starving indefinitely under sustained interactive traffic. Multiple CrispASR server instances, when explicitly enabled, are resources of the same scheduler rather than independent policy islands.

A request is cancelled by dropping its HTTP connection: stopping a File or Live job never terminates the shared server while another workflow uses it. Dictation holds its own lease on the server, so closing the other workflows does not stop it, and settings that would restart the server wait for Dictation to finish.

## Clipboard safety

On KDE Wayland, KWin ignores clipboard changes from a client without keyboard focus, so the text goes on the clipboard through Klipper (`org.kde.klipper.setClipboardContents`), which owns it through the data-control protocol. The dictated text then stays on the clipboard: the previous entry remains one step back in Klipper's history, since Klipper exposes only plain text and a late paste must never insert the old clipboard.

Each insertion is serialized: clipboard, short settle time, `Shift+Insert` through RemoteDesktop, then time for the target to read the clipboard before it changes again; what arrives meanwhile is pasted in one go. A dictation started within 10 seconds of the previous one is separated from it by a space. If the paste fails or the permission is denied, the whole text of the session is left on the clipboard and the overlay says so: nothing dictated is lost.

## Overlay

The overlay is a small `wlr-layer-shell` surface (`crates/ut-ui/src/dictation_overlay.rs`) that never takes keyboard focus. It shows the status, the text still being revised and any error.

## Diagnostics

```bash
ultratranscribr --check              # session type and portal interfaces, read-only
ultratranscribr --dictation-report   # latency summary of the recorded sessions
```

Runtime metrics are appended as JSONL to `~/.local/share/ultratranscribr/dictation-metrics.jsonl`.

See `docs/DICTATION_VALIDATION.md` for the final real-desktop campaign.

## Known validation boundary

The code can be unit-tested and statically validated without a desktop, but these points require a real CachyOS/KDE Wayland session and remain intentionally unclaimed until tested there:

- permission prompts and session recovery;
- actual focused-field paste in Firefox/Chromium, LibreOffice, Konsole and IDEs;
- focus changes while speaking;
- end-to-end latency on the target GPU/model;
- clipboard timing under real applications.
