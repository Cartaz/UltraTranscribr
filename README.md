# UltraTranscribr

UltraTranscribr è un'applicazione desktop Linux local-first per trascrizione **Live**, **File**, **Riunione** e **Dettatura globale**. È scritta in Rust (interfaccia [iced](https://iced.rs)); l'inferenza resta locale.

La configurazione di riferimento è CachyOS/Arch Linux con GPU Intel e due runtime di accelerazione:

- [CrispASR](https://github.com/CrispStrobe/CrispASR) compilato con **GGML SYCL / Level Zero** (FP16) per i modelli di trascrizione **Cohere Transcribe 2** (Nano e 2B);
- **PyTorch XPU** per gli interlocutori delle Riunioni (pyannote Community-1) e la separazione vocale Demucs, in processi Python separati che terminano a fine lavoro.

La revisione offre **Lista compatta**, **Due colonne** e **Documento continuo**,
con autosalvataggio, Undo/Redo persistenti e sincronizzazione con l'audio.
Le nuove Riunioni conservano l'originale per l'ascolto separato dal derivato per i modelli.
Dettagli e limiti verificati: [rapporto UX](docs/archive/UX_IMPLEMENTATION_2026-10-29.md).

## Funzioni principali

- Live da microfono, audio di sistema o singolo stream/applicazione.
- Dettatura globale su KDE/Wayland tramite XDG Desktop Portal.
- Trascrizione File singola o batch con timestamp ed export `.txt`, `.srt`.
- Modalità Musica con isolamento vocale Demucs/HTDemucs su Intel XPU.
- Riunioni realtime multi-sorgente oppure da registrazione audio/video esistente.
- Batch Riunioni sequenziale per elaborare più registrazioni senza inferenze GPU concorrenti, con lingua e numero interlocutori configurabili per ogni file.
- Fino a 8 sorgenti realtime conservate come tracce FLAC separate e sincronizzate.
- Diarizzazione locale ad alta accuratezza con `pyannote/speaker-diarization-community-1`.
- Timestamp parola-per-parola di Cohere Transcribe 2 per separare cambi di interlocutore anche dentro un singolo segmento di trascrizione.
- `exclusive_speaker_diarization` per assegnare il testo e diarizzazione regolare per segnalare il parlato realmente sovrapposto.
- Numero di interlocutori noto opzionale e ricalcolo della sola diarizzazione su riunioni già trascritte.
- Correzione manuale dello speaker per ogni intervento, inclusi i casi `Speaker ?`, senza sovrascrivere il risultato automatico.
- Nomi speaker e correzioni manuali senza creare una libreria biometrica/voiceprint.
- Cronologia persistente, recovery audio e retention configurabile.
- UI Dark Neumorphism nativa Wayland, icona nel vassoio, istanza unica.

## Requisiti

Configurazione supportata di riferimento:

- Linux x86_64, prima classe CachyOS/Arch + KDE;
- toolchain Rust stabile (`cargo`) per compilare l'applicazione;
- Python 3.12+ per i processi XPU;
- Intel oneAPI in `/opt/intel/oneapi`;
- Intel Compute Runtime e Level Zero;
- GPU Intel visibile a SYCL e PyTorch XPU;
- `git`, `cmake`, `ffmpeg` (con `ffprobe`);
- PipeWire-Pulse/PulseAudio per cattura di sistema/per-applicazione;
- per Dettatura globale su Wayland: `xdg-desktop-portal` e `xdg-desktop-portal-kde`.

Pacchetti Arch/CachyOS tipici:

```bash
sudo pacman -S --needed \
  rust python git cmake ffmpeg \
  intel-oneapi-basekit intel-compute-runtime level-zero \
  libpulse pipewire-pulse xdg-desktop-portal xdg-desktop-portal-kde
```

La modifica e l’applicazione delle impostazioni sono descritte in [docs/SETTINGS_VALIDATION.md](docs/SETTINGS_VALIDATION.md). Live, File e Riunione permettono di scegliere la lingua del singolo lavoro senza cambiare il predefinito globale.

## Installazione

```bash
chmod +x install.sh
./install.sh
```

Avvio canonico:

```bash
~/.local/bin/ultratranscribr
```

`--start-in-tray` avvia il programma direttamente nel vassoio. È ammessa una sola istanza per volta.

## Modelli di trascrizione

Tutta la trascrizione usa **Cohere Transcribe 2** (Apache 2.0) sul server CrispASR, in due taglie:

| Modello | Uso | Dimensione |
|---|---|---|
| **Cohere Transcribe 2 Nano** | Dettatura (Cmd/Meta+H) | 0,9 GB |
| **Cohere Transcribe 2** (2B) | Live, File, Riunioni | 4,3 GB |

Nano viene caricato all'avvio del programma, così la Dettatura è pronta subito. Quando parte un Live, un File o una Riunione, il programma scarica Nano dalla GPU e carica il 2B; qualche secondo dopo la fine dell'attività torna Nano. Se in quel momento è in corso una Dettatura con Nano, Live, File e Riunioni chiedono di attenderne la fine; una Dettatura avviata mentre è caricato il 2B usa il 2B. L'opzione **Nano sempre pronto** (Impostazioni avanzate) disattiva il caricamento automatico.

Lingue: italiano, inglese, francese, tedesco, spagnolo, portoghese, greco, olandese, polacco, cinese, giapponese, coreano, vietnamita e arabo, oltre al rilevamento automatico per Live, File e Dettatura. Le Riunioni richiedono la lingua esplicita. Cohere Transcribe 2 non usa prompt di contesto: ogni tratto viene trascritto da solo.

Su FLEURS italiano (150 frasi, Arc iGPU Meteor Lake) il 2B ha un WER dell'1,29% e Nano del 2,06%, contro il 2,32% di Whisper large-v3 e il 2,82% di Qwen3-ASR-1.7B usati in precedenza; una riunione di 10 minuti si trascrive in circa 50 secondi. I file GGUF F16 provengono da `cstr/cohere-transcribe-2.0-GGUF` e `cstr/cohere-transcribe-2.0-nano-GGUF`: sono fissati a una revisione e verificati con SHA-256, e coincidono byte per byte con una conversione locale dei pesi ufficiali.

I modelli sono nella cache XDG di UltraTranscribr e si gestiscono da **Impostazioni → Cohere Transcribe 2**. Un download interrotto riprende da dove era arrivato. I modelli Whisper e Qwen delle versioni precedenti restano su disco finché non li elimini a mano (`~/.cache/ultratranscribr/models/gguf/ggml-*.bin`, `~/.cache/ultratranscribr/models/english/qwen-*`).

## Riunioni

Le **Riunioni** trascrivono con il 2B e riconoscono gli interlocutori con **Community-1** (finestre di 3 secondi). In **Riunione**, **Prepara modelli riunioni** scarica e verifica il modello degli interlocutori (circa 33 MB); il 2B viene scaricato alla prima necessità, se manca. Ogni registrazione in coda conserva la propria lingua. Il numero di interlocutori può restare a 0.

La trascrizione procede a tratti di circa 5 minuti, tagliati nei punti di silenzio, con il VAD che separa le frasi. Poi il server di trascrizione viene fermato e Community-1 lavora in un processo XPU separato, che alla conclusione o all'annullamento termina e libera la GPU. L'avvio simultaneo di Live/File e Riunione è escluso. Audio, trascrizioni e revisione restano sul computer.

Le riunioni precedenti (Whisper o Qwen) mantengono testo, motore e correzioni salvati, e se ne possono ricalcolare gli interlocutori.

## Cosa installa `install.sh`

`install.sh` è non interattivo rispetto ai componenti di inferenza e installa sempre:

1. applicazione Rust compilata in `~/Programmi/UltraTranscribr` (`ULTRATRANSCRIBR_INSTALL_DIR` per cambiarla) con collegamento in `~/.local/bin`;
2. PyTorch e torchaudio Intel XPU pinning stabile;
3. TorchCodec compatibile richiesto da pyannote;
4. `pyannote.audio` e `demucs-infer`;
5. la revisione validata di CrispASR (o il ref scelto) compilata con SYCL, con il programma `crispasr` e le sue librerie;
6. i modelli Cohere Transcribe 2 Nano e 2B e il modello VAD;
7. integrazione desktop;
8. self-check finale dell'ambiente.

Le installazioni precedenti vengono migrate automaticamente: `install.sh` rimuove dalla `.venv` `whisper-server`, `libwhisper` e gli strumenti sperimentali Parakeet. I modelli già scaricati non vengono toccati.

Demucs non è più un componente opzionale dell'installazione. L'opzione **Isola voce** resta una scelta dell'utente durante la trascrizione musicale, ma quando viene richiesta deve funzionare sul runtime XPU: UltraTranscribr non continua silenziosamente sul file originale e non ripiega sulla CPU.

Per impostazione predefinita l'installer compila la revisione di `CrispStrobe/CrispASR` validata con questa versione (`54f973f9df62`, fissata in `install.sh`), con i sottomoduli `ggml` e `c2pa-audio`. La SHA installata viene registrata in `.venv/.ultratranscribr-crispasr-revision`: se al successivo `./install.sh` la revisione e la configurazione di build non sono cambiate, la compilazione viene saltata; se cambiano, viene pulita e ricompilata soltanto la directory di build di CrispASR, senza ricreare la `.venv` Python.

Per provare un tag, branch o commit diverso (ad esempio l'ultimo `main`):

```bash
ULTRATRANSCRIBR_CRISPASR_REF=main ./install.sh
```

È possibile passare anche una SHA completa. Una revisione diversa da quella fissata non è collaudata.

Per forzare la ricompilazione della revisione selezionata:

```bash
ULTRATRANSCRIBR_FORCE_REBUILD=1 ./install.sh
```

`ULTRATRANSCRIBR_RUST_ONLY=1 ./install.sh` aggiorna soltanto l'applicazione, senza toccare Python, CrispASR e modelli.

## Pipeline delle riunioni

Realtime e file convergono nella stessa pipeline:

```text
microfono / sistema / applicazioni        file audio/video
              |                                  |
      tracce FLAC separate                normalizzazione
              |                                  |
              +---------- FLAC mono 16 kHz ------+
                                 |
                                 v
             Cohere Transcribe 2 (2B) / CrispASR SYCL
                 segmenti + timestamp parole
                                 |
                                 v
                 pyannote Community-1 / XPU
          segmentation + speaker embeddings + VBx
                       /                 \
                      v                   v
       exclusive diarization       regular diarization
         assegna le parole        rileva overlap reale
                      \                   /
                       v                 v
                    allineamento word-level
                                 |
                                 v
                         review / export
```

Se il numero di interlocutori è noto viene passato direttamente a Community-1; `0` mantiene il conteggio automatico. UltraTranscribr assegna identificatori tecnici `SPEAKER_00`, `SPEAKER_01`, ecc. e non tenta di riconoscere l'identità reale delle persone. I nomi vengono aggiunti manualmente nella review e non viene mantenuta alcuna libreria di campioni vocali.

### Batch di registrazioni

In **Riunione → Da registrazione** è possibile selezionare più file audio/video e avviarli come coda FIFO. La coda esegue una sola pipeline Meeting alla volta, quindi Cohere Transcribe 2 e Community-1 non competono tra loro per GPU e RAM.

I campi generali di lingua e numero interlocutori diventano valori predefiniti per i file appena selezionati. Prima di avviare il batch ogni registrazione ha una propria riga modificabile: lingua e numero di interlocutori (`0` = automatico, massimo `20`) vengono congelati nel relativo job. È quindi possibile mescolare nello stesso batch, per esempio, riunioni con 4, 5 e 9 interlocutori.

Se un job fallisce, viene marcato in errore e la coda continua con quello successivo. Le riunioni completate vengono archiviate senza aprire automaticamente ogni review. **Annulla coda** interrompe la riunione corrente e annulla quelle ancora in attesa; **Pulisci completate** pulisce soltanto la vista della coda e non cancella l'Archivio. La coda è transitoria e non viene ripristinata dopo un riavvio dell'applicazione. La descrizione dettagliata è in `docs/MEETING_BATCH.md`.

### Allineamento speaker e review

Cohere Transcribe 2 produce timestamp parola-per-parola; le riunioni precedenti conservano quelli del motore di allora (Qwen o Whisper). Ogni parola viene riconciliata con la timeline `exclusive_speaker_diarization`: se un singolo segmento contiene prima una domanda di uno speaker e subito dopo la risposta di un altro, la review viene spezzata automaticamente al cambio interlocutore invece di assegnare l'intero blocco a una sola persona.

La timeline Community-1 regolare viene conservata separatamente e viene usata soltanto per rilevare sovrapposizioni acustiche reali, cioè intervalli in cui due speaker parlano contemporaneamente. In questi casi la review mostra un avviso e richiede controllo umano: da una singola traccia mono non è sempre possibile attribuire in modo affidabile ogni parola quando due persone parlano nello stesso istante.

Ogni intervento della review dispone inoltre di una scelta speaker manuale. L'override è persistito separatamente da `speaker_id`, quindi non cancella l'assegnazione automatica ed è possibile tornare a **Automatico**. Lo stesso meccanismo permette di risolvere manualmente i segmenti `Speaker ?`.

L'export TXT usa lo speaker effettivo dopo eventuali override e unisce i frammenti consecutivi attribuiti allo stesso interlocutore in un unico blocco leggibile. I segmenti senza speaker certo restano separati. Gli export SRT mantengono invece i segmenti temporali originali per non creare sottotitoli eccessivamente lunghi.

Le riunioni create prima dell'introduzione dei timestamp parola-per-parola continuano a funzionare con l'allineamento segment-level storico. Un semplice ricalcolo della diarizzazione non può inventare word timestamps che non erano stati salvati, ma la correzione manuale dello speaker resta disponibile.

### Ricalcolo della diarizzazione

Dalla review di una Riunione è possibile scegliere nuovamente il numero di interlocutori e usare **Ricalcola diarizzazione**. Questo percorso non ritrascrive l'audio: riusa il FLAC canonico conservato e i segmenti timestampati già persistiti (Cohere Transcribe 2 o, per le riunioni precedenti, Qwen o Whisper), quindi sostituisce soltanto la diarizzazione e il relativo allineamento speaker.

Il risultato precedente viene sostituito solo dopo un ricalcolo completato con successo. Se Community-1 fallisce o l'operazione viene annullata, review e diarizzazione già salvate restano utilizzabili. Le correzioni manuali di testo e speaker vengono riapplicate quando la loro identità di provenienza è ancora compatibile; gli ID speaker vengono inoltre stabilizzati per sovrapposizione temporale con la diarizzazione precedente, così i nomi manuali restano associati per quanto possibile allo stesso interlocutore.

Il ricalcolo richiede che l'audio della Riunione sia ancora conservato. Dopo **Elimina audio** o dopo la retention automatica, la sola trascrizione testuale non è sufficiente per eseguire nuovamente Community-1.

### Primo download di Community-1

Community-1 è utilizzabile localmente ma il repository ufficiale Hugging Face richiede una tantum l'accettazione delle condizioni. Prima della prima Riunione:

1. accettare le condizioni di `pyannote/speaker-diarization-community-1` su Hugging Face;
2. autenticare la macchina:

```bash
.venv/bin/hf auth login
```

**Prepara modelli riunioni** scarica le revisioni fissate in `config/meeting-models.json` e ne verifica dimensione e SHA-256; le esecuzioni successive caricano i modelli da disco, senza rete.

Il token Hugging Face non viene scritto nelle impostazioni di UltraTranscribr.

## Runtime GPU e policy di fallback

UltraTranscribr usa un unico proprietario del runtime PyTorch XPU per Community-1 e Demucs. Il preflight verifica `torch.xpu`, rileva almeno una GPU e svolge una reale operazione tensoriale prima di considerare il runtime disponibile.

Non esistono fallback automatici a:

- diarizzazione Sherpa/ONNX;
- diarizzazione CPU;
- Demucs CPU;
- trascrizione del mix originale quando l'utente ha richiesto l'isolamento vocale.

Un requisito GPU non soddisfatto produce invece un errore esplicito e diagnosticabile.

## Self-check

```bash
ultratranscribr --check
```

Il report controlla cartella del programma, oneAPI, Level Zero, Compute Runtime, GPU Intel, `ffmpeg`/`ffprobe`, CrispASR SYCL, modelli Cohere Transcribe 2 e VAD, PyTorch XPU con una vera operazione sulla GPU e le dipendenze Python. Per la Dettatura globale segnala, senza considerarli bloccanti, la sessione Wayland e i portali necessari.

`ultratranscribr --check-asr` verifica soltanto CrispASR, `--prepare-models` scarica i modelli Cohere Transcribe 2 e il VAD, `--dictation-report` riassume le latenze misurate della Dettatura.

Non eseguire prima `source /opt/intel/oneapi/setvars.sh`: PyTorch XPU usa le proprie librerie Intel e quelle di oneAPI ne impediscono il caricamento. CrispASR riceve l'ambiente oneAPI in modo isolato dal programma.

## Dati e privacy

Percorsi XDG principali:

```text
Configurazione:      ~/.config/ultratranscribr/
Dati/storico:        ~/.local/share/ultratranscribr/
Registrazioni:       ~/.local/share/ultratranscribr/recordings/
Cache/modelli:       ~/.cache/ultratranscribr/
Log:                 ~/.config/ultratranscribr/ultratranscribr.log
```

Trascrizione, diarizzazione e separazione vocale vengono eseguite localmente. La rete è necessaria per il download iniziale dei modelli; l'audio e i transcript non vengono inviati a Hugging Face dalla pipeline di diarizzazione.

## Sviluppo e test

```bash
cargo fmt --all --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
python -m compileall -q core config tests
.venv/bin/python -m unittest discover -s tests
bash -n install.sh
```

La compilazione richiede le librerie di sviluppo di PulseAudio (`libpulse`) e `libxkbcommon`; i test usano `ffmpeg`. La CI esegue gli stessi controlli senza fingere la presenza di una GPU Intel reale: PyTorch XPU, Community-1 e HTDemucs si collaudano sul sistema target.

| Cartella | Contenuto |
|---|---|
| `crates/ut-core` | regole pure: testo, tempi, allineamento interlocutori, export, impostazioni |
| `crates/ut-infra` | audio PulseAudio/PipeWire, server CrispASR, processi XPU, archivio, portali, controller dei flussi |
| `crates/ut-ui` | interfaccia iced, vassoio, overlay della dettatura |
| `crates/suite-ui` | stile grafico; copia di quello di `rust-suite-common`, che usa ancora iced 0.13 |
| `vendor/softbuffer` | softbuffer 0.4.8 corretto: senza, l'interfaccia si ferma quando un'altra finestra la copre |
| `vendor/wayland-client` | wayland-client 0.31.15 corretto: senza, l'app si chiude quando scompare l'ultimo dispositivo di puntamento |
| `core`, `config` | processo Python XPU degli interlocutori e di Demucs (`core/xpu_worker.py`) |

Le schermate si rigenerano, con dati fittizi e cartelle isolate, con `cargo run --release --features capture -- --capture-ui CARTELLA --populated`.

La documentazione della pipeline Riunione è in `docs/MEETING_PIPELINE.md`; il batch Riunioni è descritto in `docs/MEETING_BATCH.md`; quella della Dettatura globale in `docs/DICTATION.md` e `docs/DICTATION_VALIDATION.md`; il collaudo manuale in `docs/SYSTEM_TEST_SUITE.md`.

## Licenza

MIT, vedi [LICENSE](LICENSE).

Gli audit e i collaudi delle versioni Python/QML precedenti sono in [docs/archive](docs/archive/README.md).
