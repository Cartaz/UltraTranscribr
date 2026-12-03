# UltraTranscribr

UltraTranscribr è un'applicazione desktop Linux local-first per trascrizione **Live**, **File**, **Riunione** e **Dettatura globale**. È scritta in Rust (interfaccia [iced](https://iced.rs)); l'inferenza resta locale.

La configurazione di riferimento è CachyOS/Arch Linux con GPU Intel e due runtime di accelerazione:

- `whisper.cpp` compilato con **GGML SYCL / Level Zero** (FP16) per Whisper;
- **PyTorch XPU** per le Riunioni (Qwen, pyannote) e la separazione vocale Demucs, in processi Python separati che terminano a fine lavoro.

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
- Timestamp parola-per-parola dagli allineatori Qwen/CTC (Whisper per le riunioni precedenti) per separare cambi di interlocutore anche dentro un singolo segmento di trascrizione.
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

Le nuove **Riunioni** usano **Qwen3-ASR-1.7B** per il testo e **Community-1**
con finestre di 3 secondi per gli interlocutori. Live, Dettatura e File continuano
a usare Whisper; il modello predefinito resta **large-v3**.

I componenti Qwen sono inclusi nell'installazione (`ULTRATRANSCRIBR_QWEN=0 ./install.sh` li salta, ma senza di essi le Riunioni non sono disponibili; `ULTRATRANSCRIBR_ENGLISH` è il vecchio nome della stessa opzione). In **Riunione**, usa
**Prepara modelli riunioni** per scaricare e verificare circa 6,3 GB di modelli
locali. Scegli `it` per l'italiano o `en` per l'inglese; ogni registrazione in coda
conserva la propria lingua e il motore. Il numero di interlocutori può restare a 0.

Whisper viene fermato e liberato prima dell'analisi della riunione. Qwen,
l'allineamento delle parole e Community-1 lavorano in processi successivi;
alla conclusione o all'annullamento i processi terminano e liberano i modelli.
Al successivo avvio Live/File Whisper viene ricaricato automaticamente.
L'avvio simultaneo di Live/File e Riunione è escluso, anche durante il cambio.
Audio, trascrizioni e revisione restano sul computer.

L'inglese conserva il doppio allineamento acustico CTC/Qwen validato nei test.
L'italiano e le altre lingue supportate usano l'allineatore multilingue Qwen:
il modello CTC inglese non viene usato su parole italiane. I miglioramenti di
accuratezza misurati sull'inglese non sono una garanzia per l'italiano.
Le riunioni precedenti mantengono il motore e le correzioni salvati.

`install.sh` è non interattivo rispetto ai componenti di inferenza e installa sempre:

1. applicazione Rust compilata in `~/Programmi/UltraTranscribr` (`ULTRATRANSCRIBR_INSTALL_DIR` per cambiarla) con collegamento in `~/.local/bin`;
2. PyTorch e torchaudio Intel XPU pinning stabile;
3. TorchCodec compatibile richiesto da pyannote;
4. `pyannote.audio`, `demucs-infer` e i componenti Qwen;
5. la revisione validata di `whisper.cpp` (o il ref scelto) compilata con SYCL e il runtime `whisper-server`;
6. modello Whisper predefinito `large-v3` e modello VAD;
7. integrazione desktop;
8. self-check finale dell'ambiente.

Le installazioni precedenti che contenevano gli strumenti sperimentali Parakeet vengono migrate automaticamente: `install.sh` rimuove `parakeet-cli`, `parakeet-quantize` e le relative librerie dalla `.venv`. Parakeet non fa parte del runtime applicativo supportato.

Demucs non è più un componente opzionale dell'installazione. L'opzione **Isola voce** resta una scelta dell'utente durante la trascrizione musicale, ma quando viene richiesta deve funzionare sul runtime XPU: UltraTranscribr non continua silenziosamente sul file originale e non ripiega sulla CPU.

Per impostazione predefinita l'installer compila la revisione di `ggml-org/whisper.cpp` validata con questa versione (`284029c07012`, fissata in `install.sh`): `master` cambia di continuo e la patch dei tempi VAD o la build SYCL possono rompersi senza preavviso. La SHA installata viene registrata in `.venv/.ultratranscribr-whisper-revision`: se al successivo `./install.sh` la revisione e la configurazione di build non sono cambiate, la compilazione viene saltata; se cambiano, viene pulita e ricompilata soltanto la directory di build di whisper.cpp, senza ricreare la `.venv` Python.

Per provare un tag, branch o commit diverso (ad esempio l'ultimo `master`):

```bash
ULTRATRANSCRIBR_WHISPER_REF=master ./install.sh
```

È possibile passare anche una SHA completa. Una revisione diversa da quella fissata non è collaudata: se la patch dei tempi non si applica l'installer si ferma prima di compilare.

Per forzare la ricompilazione della revisione selezionata:

```bash
ULTRATRANSCRIBR_FORCE_REBUILD=1 ./install.sh
```

`ULTRATRANSCRIBR_RUST_ONLY=1 ./install.sh` aggiorna soltanto l'applicazione, senza toccare Python, whisper.cpp e modelli.

## Modelli Whisper

La UI gestisce:

- Large v3 — `large-v3` (**predefinito**)

I modelli sono mantenuti nella cache XDG di UltraTranscribr e possono essere gestiti dalla UI. Ogni download è fissato a una revisione e verificato con SHA-256; un download interrotto riprende da dove era arrivato.

## Riunioni e diarizzazione

Realtime e file convergono nella stessa pipeline:

```text
microfono / sistema / applicazioni        file audio/video
              |                                  |
      tracce FLAC separate                normalizzazione
              |                                  |
              +---------- FLAC mono 16 kHz ------+
                                 |
                                 v
                    Qwen ASR + allineatori locali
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

In **Riunione → Da registrazione** è possibile selezionare più file audio/video e avviarli come coda FIFO. La coda esegue una sola pipeline Meeting alla volta, quindi Qwen e Community-1 su XPU non competono tra loro per GPU e RAM.

I campi generali di lingua e numero interlocutori diventano valori predefiniti per i file appena selezionati. Prima di avviare il batch ogni registrazione ha una propria riga modificabile: lingua e numero di interlocutori (`0` = automatico, massimo `20`) vengono congelati nel relativo job. È quindi possibile mescolare nello stesso batch, per esempio, riunioni con 4, 5 e 9 interlocutori.

Se un job fallisce, viene marcato in errore e la coda continua con quello successivo. Le riunioni completate vengono archiviate senza aprire automaticamente ogni review. **Annulla coda** interrompe la riunione corrente e annulla quelle ancora in attesa; **Pulisci completate** pulisce soltanto la vista della coda e non cancella l'Archivio. La coda è transitoria e non viene ripristinata dopo un riavvio dell'applicazione. La descrizione dettagliata è in `docs/MEETING_BATCH.md`.

### Allineamento speaker e review

Per le nuove riunioni gli allineatori Qwen producono timestamp parola-per-parola; le riunioni Whisper precedenti conservano quelli restituiti da whisper.cpp. Ogni parola viene riconciliata con la timeline `exclusive_speaker_diarization`: se un singolo segmento contiene prima una domanda di uno speaker e subito dopo la risposta di un altro, la review viene spezzata automaticamente al cambio interlocutore invece di assegnare l'intero blocco a una sola persona.

La timeline Community-1 regolare viene conservata separatamente e viene usata soltanto per rilevare sovrapposizioni acustiche reali, cioè intervalli in cui due speaker parlano contemporaneamente. In questi casi la review mostra un avviso e richiede controllo umano: da una singola traccia mono non è sempre possibile attribuire in modo affidabile ogni parola quando due persone parlano nello stesso istante.

Ogni intervento della review dispone inoltre di una scelta speaker manuale. L'override è persistito separatamente da `speaker_id`, quindi non cancella l'assegnazione automatica ed è possibile tornare a **Automatico**. Lo stesso meccanismo permette di risolvere manualmente i segmenti `Speaker ?`.

L'export TXT usa lo speaker effettivo dopo eventuali override e unisce i frammenti consecutivi attribuiti allo stesso interlocutore in un unico blocco leggibile. I segmenti senza speaker certo restano separati. Gli export SRT mantengono invece i segmenti temporali originali per non creare sottotitoli eccessivamente lunghi.

Le riunioni create prima dell'introduzione dei timestamp parola-per-parola continuano a funzionare con l'allineamento segment-level storico. Un semplice ricalcolo della diarizzazione non può inventare word timestamps che non erano stati salvati, ma la correzione manuale dello speaker resta disponibile.

### Ricalcolo della diarizzazione

Dalla review di una Riunione è possibile scegliere nuovamente il numero di interlocutori e usare **Ricalcola diarizzazione**. Questo percorso non ritrascrive l'audio: riusa il FLAC canonico conservato e i segmenti timestampati già persistiti (Qwen o, per le riunioni precedenti, Whisper), quindi sostituisce soltanto la diarizzazione e il relativo allineamento speaker.

Il risultato precedente viene sostituito solo dopo un ricalcolo completato con successo. Se Community-1 fallisce o l'operazione viene annullata, review e diarizzazione già salvate restano utilizzabili. Le correzioni manuali di testo e speaker vengono riapplicate quando la loro identità di provenienza è ancora compatibile; gli ID speaker vengono inoltre stabilizzati per sovrapposizione temporale con la diarizzazione precedente, così i nomi manuali restano associati per quanto possibile allo stesso interlocutore.

Il ricalcolo richiede che l'audio della Riunione sia ancora conservato. Dopo **Elimina audio** o dopo la retention automatica, la sola trascrizione testuale non è sufficiente per eseguire nuovamente Community-1.

### Primo download di Community-1

Community-1 è utilizzabile localmente ma il repository ufficiale Hugging Face richiede una tantum l'accettazione delle condizioni. Prima della prima Riunione:

1. accettare le condizioni di `pyannote/speaker-diarization-community-1` su Hugging Face;
2. autenticare la macchina:

```bash
.venv/bin/hf auth login
```

**Prepara modelli riunioni** scarica le revisioni fissate in `config/qwen-models.json` e ne verifica dimensione e SHA-256; le esecuzioni successive caricano i modelli da disco, senza rete.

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

Il report controlla cartella del programma, oneAPI, Level Zero, Compute Runtime, GPU Intel, `ffmpeg`/`ffprobe`, `whisper-server` SYCL, modelli Whisper e VAD, PyTorch XPU con una vera operazione sulla GPU e le dipendenze Python. Per la Dettatura globale segnala, senza considerarli bloccanti, la sessione Wayland e i portali necessari.

`ultratranscribr --check-whisper` verifica soltanto `whisper-server`, `--prepare-models` scarica i modelli Whisper predefiniti, `--dictation-report` riassume le latenze misurate della Dettatura.

Non eseguire prima `source /opt/intel/oneapi/setvars.sh`: PyTorch XPU usa le proprie librerie Intel e quelle di oneAPI ne impediscono il caricamento. `whisper-server` riceve l'ambiente oneAPI in modo isolato dal programma.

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
| `crates/ut-infra` | audio PulseAudio/PipeWire, `whisper-server`, processi XPU, archivio, portali, controller dei flussi |
| `crates/ut-ui` | interfaccia iced, vassoio, overlay della dettatura |
| `crates/suite-ui` | stile grafico; copia di quello di `rust-suite-common`, che usa ancora iced 0.13 |
| `vendor/softbuffer` | softbuffer 0.4.8 corretto: senza, l'interfaccia si ferma quando un'altra finestra la copre |
| `vendor/wayland-client` | wayland-client 0.31.15 corretto: senza, l'app si chiude quando scompare l'ultimo dispositivo di puntamento |
| `core`, `config` | processo Python XPU delle Riunioni e di Demucs (`core/qwen_worker.py`) |

Le schermate si rigenerano, con dati fittizi e cartelle isolate, con `cargo run --release --features capture -- --capture-ui CARTELLA --populated`.

La documentazione della pipeline Riunione è in `docs/MEETING_PIPELINE.md`; il batch Riunioni è descritto in `docs/MEETING_BATCH.md`; quella della Dettatura globale in `docs/DICTATION.md` e `docs/DICTATION_VALIDATION.md`; il collaudo manuale in `docs/SYSTEM_TEST_SUITE.md`.

## Licenza

MIT, vedi [LICENSE](LICENSE).

Gli audit e i collaudi delle versioni Python/QML precedenti sono in [docs/archive](docs/archive/README.md).
