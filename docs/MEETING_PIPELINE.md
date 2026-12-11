# Meeting pipeline

La modalità Riunione non implementa una pipeline microfono separata. Aggiunge diarizzazione, labeling e revisione a due ingressi canonici:

- realtime multi-sorgente: microfono, audio di sistema o singola applicazione, fino a 8 sorgenti;
- file audio/video già registrato.

## Realtime

Ogni sorgente viene risolta dal servizio condiviso con Live. Le sorgenti applicazione usano lease di routing PipeWire/PulseAudio reversibili. Ogni sorgente viene registrata separatamente in FLAC mono 16 kHz. Alla chiusura le tracce vengono allineate usando il timestamp monotonic del primo campione e mixate a blocchi in un FLAC canonico, senza caricare l'intera riunione in RAM.

## File

Il media importato viene normalizzato in FLAC mono 16 kHz. La registrazione canonica risultante entra direttamente nella stessa fase di analisi del realtime.

## Analisi comune

```text
realtime sources -> separate tracks -> synchronized canonical mix --+
                                                                  |
file media ---------> normalized canonical recording -------------+
                                                                  |
                                                                  v
                                         Cohere Transcribe 2 (2B) / CrispASR SYCL
                                            ~5 min pieces cut at quiet points, VAD
                                                segments + word timestamps
                                                                  |
                                                                  v
                                              pyannote Community-1 / XPU
                                           segmentation + embeddings + VBx
                                                        /                 \
                                                       v                   v
                                      exclusive speaker diarization   speaker diarization
                                           text assignment            overlap evidence
                                                        \                 /
                                                         v               v
                                                   meeting_alignment
                                                         word-level
                                                             |
                                                             v
                                                      review / export
```

La trascrizione usa Cohere Transcribe 2 (2B) sul server CrispASR, lo stesso di Live, File e Dettatura: se è caricato Nano, il server riparte con il 2B. Il controller (Rust) decodifica il FLAC canonico in PCM 16 kHz, lo invia a tratti di circa 5 minuti tagliati nel frame di 100 ms più silenzioso degli ultimi 20 s, con il VAD attivo, e riporta i tempi di ogni tratto sulla timeline della riunione. I timestamp delle parole arrivano direttamente dal modello: non servono allineatori separati. Poi il server viene fermato e le fasi `prepare_diar` e `diar` di Community-1 girano in processi XPU successivi; alla fine Nano torna a essere caricato. Il manifest `config/meeting-models.json` fissa modelli e parametri Community-1 (finestra 3 s). I metadati registrano `cohere_meeting`, lingua, impronte e provenienza (motore, file del modello, numero di richieste, durata). Le riunioni precedenti (`qwen_meeting`, `english_qwen`, `whisper`) restano leggibili e se ne possono ricalcolare le voci.

La diarizzazione usa esclusivamente `pyannote/speaker-diarization-community-1`. Se il numero di interlocutori è noto viene passato come `num_speakers`; `0` mantiene il conteggio automatico.

Le reti neurali di Community-1 vengono eseguite sul runtime condiviso PyTorch XPU della GPU Intel. UltraTranscribr non effettua fallback automatico a CPU o al precedente backend sherpa-onnx: un runtime XPU non disponibile produce un errore esplicito.

Il modello Community-1 viene scaricato una sola volta nella cache XDG dell'applicazione e poi caricato da disco. Il repository ufficiale Hugging Face è gated: prima del primo download l'utente deve accettarne le condizioni e autenticare localmente `huggingface-hub`; il token non viene salvato nelle impostazioni di UltraTranscribr.

## Word-level speaker alignment

CrispASR viene interrogato in `verbose_json` con `timestamp_granularities[]=word`. I record `words` restano insieme ai segmenti canonici nello storico, come per le riunioni precedenti (Qwen, Whisper):

```text
segment
  start / end / text
  words[]
    word / start / end / probability
```

`meeting_alignment.align_speakers` usa `exclusive_speaker_diarization` per assegnare ogni parola a uno speaker. Parole contigue attribuite allo stesso speaker vengono raggruppate in un intervento di review. Se un singolo segmento riconosciuto contiene un cambio A -> B, il segmento viene quindi spezzato senza modificare il transcript raw.

Le riunioni storiche che non contengono `words` restano compatibili: per esse l'allineamento usa il precedente calcolo a livello di segmento basato sulla sovrapposizione temporale dominante. Non viene inventato timing che non esiste.

## Parlato sovrapposto

Community-1 restituisce due timeline con responsabilità diverse:

- `exclusive_speaker_diarization`: un solo speaker per istante; è la sorgente canonica per attribuire il testo;
- `speaker_diarization`: può contenere più speaker simultanei; viene conservata separatamente per segnalare vero overlap acustico.

Il semplice passaggio sequenziale da A a B non è etichettato come overlap. La review segnala sovrapposizione soltanto quando due turni della timeline regolare condividono realmente un intervallo temporale significativo.

Con audio mono e due persone che pronunciano parole nello stesso istante, l'attribuzione testuale può restare intrinsecamente ambigua. UltraTranscribr non finge quindi una separazione certa: mostra l'overlap e lascia la decisione finale all'utente.

## Correzione manuale dello speaker

Ogni intervento di review conserva separatamente:

- `speaker_id`: risultato automatico;
- `speaker_override`: scelta manuale opzionale.

La UI permette di scegliere uno degli speaker noti o tornare a **Automatico**. Questo rende correggibili anche i segmenti `Speaker ?` senza distruggere il dato prodotto dal modello. `MeetingStore` valida l'override contro gli speaker effettivamente presenti e TXT/SRT usano lo speaker effettivo (`override` se presente, altrimenti automatico).

Le correzioni di testo continuano a vivere nel campo `text`, separato da `raw_text`. Le due classi di correzione sono quindi indipendenti e reversibili rispetto all'output automatico.

## Ricalcolo su una Riunione già trascritta

La review espone **Ricalcola diarizzazione** finché il FLAC canonico della Riunione esiste. Il ricalcolo è una pipeline distinta solo nel lifecycle, non nell'algoritmo di diarizzazione:

```text
FLAC canonico persistito -----------+
                                    |
segmenti riconosciuti persistiti --------+--> Community-1 / XPU
                                             |
                                  +----------+----------+
                                  |                     |
                         exclusive timeline       regular timeline
                                  |                     |
                                  +----------+----------+
                                             |
                               stabilizzazione speaker ID
                                             |
                                      meeting_alignment
                                             |
                       ripristino testo + speaker_override compatibili
                                             |
                                   replace-on-success
```

Il motore di trascrizione non viene avviato in questo percorso. Il numero di interlocutori può essere cambiato prima del ricalcolo (`0` = automatico, massimo 20) e viene persistito soltanto insieme a un nuovo risultato valido.

Il precedente output viene trattato come last-known-good: diarizzazione, review, nomi speaker e stato persistiti non vengono cancellati prima dell'inferenza. Se Community-1 fallisce o il ricalcolo viene annullato, il risultato precedente rimane disponibile. Solo dopo successo `MeetingStore.set_diarization` sostituisce atomicamente le due timeline e la review e aggiorna il numero di interlocutori.

Poiché i cluster Community-1 sono locali alla singola esecuzione, un rerun può rinumerarli. UltraTranscribr confronta la nuova timeline exclusive con quella precedente tramite sovrapposizione temporale e applica un mapping uno-a-uno deterministico verso gli ID `SPEAKER_xx` esistenti. Lo stesso mapping viene applicato alla timeline regolare, mantenendo coerenti overlap, nomi e review.

Le correzioni manuali vengono riapplicate soltanto quando l'identità di provenienza del riconoscitore è ancora compatibile. Per i nuovi interventi word-level l'identità comprende indice del segmento sorgente e range di parole; per i segmenti legacy usa timestamp e raw text.

Un rerun di una vecchia riunione priva di word timestamps migliora eventualmente il clustering Community-1, ma non può trasformarla retroattivamente in word-level: per ottenere quel dato serve una nuova trascrizione. La correzione manuale dello speaker resta comunque disponibile.

Se l'audio è stato eliminato manualmente o dalla retention automatica, la sola trascrizione non contiene informazione acustica sufficiente e il ricalcolo non viene esposto come disponibile.

## Ownership

- `ut-infra/controller/meeting.rs` possiede cattura, lifecycle, trascrizione a tratti, fasi e ricalcolo delle voci.
- `ut-infra/asr.rs` possiede il pool del server CrispASR e le richieste cancellabili.
- `ut-infra/xpu_worker.rs` avvia una fase per volta di `core/xpu_worker.py` in un processo isolato e ne controlla la fine.
- `core/speaker_diarization.py` possiede una singola inferenza Community-1 e restituisce entrambe le timeline.
- `ut-core/meeting_alignment.rs` è dominio puro: riconcilia i tempi, stabilizza gli ID e conserva le correzioni compatibili.
- `ut-infra/meeting_store.rs` possiede sidecar, correzioni manuali, undo/redo persistenti, export e audio conservato; `history_store.rs` conserva testo e segmenti.
- `ut-ui/review.rs` mantiene soltanto lo stato di presentazione della revisione e la coda dei salvataggi.


## Revisione UX del 29 ottobre 2026

Le nuove importazioni conservano una copia byte-identica dell'originale per il player.
Le nuove catture conservano tracce e mix a 48 kHz mono per l'ascolto, con un derivato
16 kHz distinto per i modelli. Gli originali mancanti nelle vecchie riunioni sono
segnalati. Testo e speaker si salvano automaticamente; Undo/Redo appartengono al
documento persistente. Lista compatta, Due colonne e Documento continuo condividono
la stessa revisione e possono seguire l'audio. Vedi il
[rapporto di verifica UX](archive/UX_IMPLEMENTATION_2026-10-29.md) per prove e limiti.
