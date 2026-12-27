//! SPSC ring from the decoder to the callback of cpal, **with no lock in the callback**.
//!
//! - The producer (the engine's thread) is the only one that writes `write` and the samples after it, published with
//!   `Release`. The consumer (the callback) is the only one that moves `read`, and gives the space back with `Release`.
//! - A flush (a new track, a seek, a stop) marks in `from` where the new stretch starts: at what was written until then.
//!   The callback goes there before it takes anything, so what was decoded before is left out and all that came after is
//!   heard, however much of it there is by the time the callback runs.
//! - The window flushes too, at the moment of a seek, and the engine again once it has done it. The mark only goes up: a
//!   flush of the window that comes late does not bring back what the engine already left out.
//! - `epoch` counts the flushes, and tells the end of this stretch from that of another.
//!
//! What is in the ring is always **interleaved stereo f32 at the rate of the device**. How much was heard since `from` is
//! the master clock: it only goes on when the callback takes something, so a pause stops it.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Segundos → frames na taxa `rate` (arredonda; entradas inválidas = 0).
pub(super) fn secs_to_frames(secs: f64, rate: u32) -> u64 {
    if !secs.is_finite() || secs <= 0.0 || rate == 0 {
        return 0;
    }
    (secs * f64::from(rate)).round() as u64
}

/// Frames → segundos (taxa 0 = 0,0).
pub(super) fn frames_to_secs(frames: u64, rate: u32) -> f64 {
    if rate == 0 { 0.0 } else { frames as f64 / f64::from(rate) }
}

pub(super) struct SampleRing {
    /// Amostras em bits de f32 (`AtomicU32`): produtor e consumidor acessam
    /// sem lock e sem `unsafe`; a ordem é garantida pelos índices
    /// Release/Acquire.
    data: Box<[AtomicU32]>,
    /// Capacidade em frames (potência de 2 → máscara no índice).
    cap: usize,
    /// Total de frames já publicados (monotônico).
    write: AtomicU64,
    /// Total de frames já consumidos (monotônico).
    read: AtomicU64,
    /// Incrementado pelo produtor a cada flush (seek/stop/play).
    epoch: AtomicU64,
    /// Frames do ponto de origem do trecho atual (seek inicial).
    base: AtomicU64,
    /// The first frame of this stretch, as `write` and `read` count them. What was heard is `read` less this.
    from: AtomicU64,
    eof: AtomicBool,
    /// Época em que o callback sinalizou o fim (`u64::MAX` = nenhum).
    /// Carimbar a época evita um "fim" atrasado da faixa anterior chegar
    /// depois do Play da próxima (o flush invalida o aviso).
    ended_epoch: AtomicU64,
    paused: AtomicBool,
    /// Ganho do usuário 0..=1 em bits de f32.
    gain: AtomicU32,
    muted: AtomicBool,
    rate: u32,
}

impl SampleRing {
    pub(super) fn new(rate: u32, cap_frames: usize) -> Self {
        let cap = cap_frames.max(2).next_power_of_two();
        Self {
            data: (0..cap * 2).map(|_| AtomicU32::new(0)).collect::<Vec<_>>().into_boxed_slice(),
            cap,
            write: AtomicU64::new(0),
            read: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            base: AtomicU64::new(0),
            from: AtomicU64::new(0),
            eof: AtomicBool::new(false),
            ended_epoch: AtomicU64::new(u64::MAX),
            paused: AtomicBool::new(true),
            gain: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            rate,
        }
    }

    /// Enfileira `samples` (stereo entrelaçado). Devolve quantos **frames**
    /// couberam; o chamador mantém o resto e tenta de novo (ring cheio =
    /// decoder dorme).
    pub(super) fn push(&self, samples: &[f32]) -> usize {
        let total = samples.len() / 2;
        let mask = self.cap - 1;
        let mut done = 0;
        while done < total {
            let r = self.read.load(Ordering::Acquire);
            let w = self.write.load(Ordering::Relaxed);
            let used = w.saturating_sub(r) as usize;
            let free = self.cap.saturating_sub(used);
            if free == 0 {
                break;
            }
            let n = free.min(total - done);
            let mut i = 0;
            while i < n {
                let slot = ((w as usize + i) & mask) * 2;
                // Até o fim do anel numa cópia só.
                let take = (n - i).min(self.cap - slot / 2);
                let src = &samples[(done + i) * 2..(done + i + take) * 2];
                for (dst, s) in self.data[slot..slot + take * 2].iter().zip(src) {
                    dst.store(s.to_bits(), Ordering::Relaxed);
                }
                i += take;
            }
            self.write.store(w + n as u64, Ordering::Release);
            done += n;
        }
        done
    }

    /// Consome até `out.len()/2` frames para `out` (stereo entrelaçado).
    /// Retorna os frames preenchidos. Roda **no callback**: sem lock, sem
    /// alocação, sem panic (índices mascarados).
    pub(super) fn fill(&self, out: &mut [f32]) -> usize {
        // In this order: an end that was announced comes with all the samples before it, and samples that are here come with
        // the mark of the flush they followed.
        let epoch = self.epoch.load(Ordering::Acquire);
        let eof = self.eof.load(Ordering::Acquire);
        let w = self.write.load(Ordering::Acquire);
        let r = self.read.load(Ordering::Relaxed).max(self.from.load(Ordering::Acquire));
        self.read.store(r, Ordering::Release);
        if self.paused.load(Ordering::Relaxed) {
            return 0;
        }
        let want = out.len() / 2;
        // Nothing, when the flush came after `w` was read.
        let avail = w.saturating_sub(r) as usize;
        let n = want.min(avail);
        if n > 0 {
            let mask = self.cap - 1;
            let mut i = 0;
            while i < n {
                let slot = ((r as usize + i) & mask) * 2;
                let take = (n - i).min(self.cap - slot / 2);
                let dst = &mut out[i * 2..(i + take) * 2];
                for (d, src) in dst.iter_mut().zip(&self.data[slot..slot + take * 2]) {
                    *d = f32::from_bits(src.load(Ordering::Relaxed));
                }
                i += take;
            }
            self.read.store(r + n as u64, Ordering::Release);
        }
        // Fim de faixa: só quando o buffer esvaziou e o decoder sinalizou EOF.
        // O aviso leva a época observada nesta chamada: se um flush (troca de
        // faixa/seek) já aconteceu, `take_ended` não casa e o fim da faixa
        // anterior não pula a próxima.
        if n >= avail && eof && !self.paused.load(Ordering::Relaxed) {
            self.ended_epoch.store(epoch, Ordering::Release);
        }
        n
    }

    /// A new stretch, from `base_frames` of the track: what is in the ring now is not heard, and what comes next is.
    pub(super) fn flush(&self, base_frames: u64) {
        self.eof.store(false, Ordering::Release);
        self.ended_epoch.store(u64::MAX, Ordering::Release);
        // Before `base`: with it and the mark of before, the clock would jump ahead by all that was heard until now.
        self.leave_out(self.write.load(Ordering::Acquire));
        self.base.store(base_frames, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// Nothing before `frame` is heard any more. Never less than what another flush left out.
    fn leave_out(&self, frame: u64) {
        self.from.fetch_max(frame, Ordering::AcqRel);
    }

    pub(super) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub(super) fn set_volume(&self, gain: f32) {
        let g = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 1.0 };
        self.gain.store(g.to_bits(), Ordering::Relaxed);
    }

    pub(super) fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    /// (ganho, mudo) — lido pelo callback a cada buffer.
    pub(super) fn gain(&self) -> (f32, bool) {
        (f32::from_bits(self.gain.load(Ordering::Relaxed)), self.muted.load(Ordering::Relaxed))
    }

    pub(super) fn set_eof(&self, eof: bool) {
        self.eof.store(eof, Ordering::Release);
    }

    /// Consome o "chegou ao fim" (uma vez), só se o aviso é da época atual.
    pub(super) fn take_ended(&self) -> bool {
        let epoch = self.epoch.load(Ordering::Acquire);
        if self.ended_epoch.load(Ordering::Acquire) != epoch {
            return false;
        }
        self.ended_epoch.compare_exchange(epoch, u64::MAX, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// Posição do relógio mestre em segundos.
    pub(super) fn position_secs(&self) -> f64 {
        // In this order: never the base of a stretch with the mark of the one before, nor `read` past a mark not seen.
        let base = self.base.load(Ordering::Acquire);
        let read = self.read.load(Ordering::Acquire);
        // The callback has yet to get to the mark: nothing of this stretch was heard.
        let heard = read.saturating_sub(self.from.load(Ordering::Acquire));
        frames_to_secs(base.saturating_add(heard), self.rate)
    }

    /// Taxa do device dona deste ring (frames/segundo).
    pub(super) fn rate(&self) -> u32 {
        self.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(frames: usize, tag: f32) -> Vec<f32> {
        (0..frames).flat_map(|i| [i as f32 + tag, -(i as f32) - tag]).collect()
    }

    #[test]
    fn push_e_fill_devolvem_as_mesmas_amostras() {
        let ring = SampleRing::new(48_000, 1024);
        ring.set_paused(false);
        let input = stereo(100, 0.0);
        assert_eq!(ring.push(&input), 100);
        let mut out = vec![0.0; 200];
        assert_eq!(ring.fill(&mut out), 100);
        assert_eq!(out, input);
    }

    #[test]
    fn ring_cheio_aceita_so_o_que_cabe_e_da_a_volta() {
        let ring = SampleRing::new(48_000, 4);
        ring.set_paused(false);
        assert_eq!(ring.push(&stereo(6, 0.0)), 4);
        let mut out = vec![0.0; 8];
        assert_eq!(ring.fill(&mut out), 4);
        // 4 lidos + 3 escritos: exercita o wrap-around do anel de 4 frames.
        let more = stereo(3, 100.0);
        assert_eq!(ring.push(&more), 3);
        assert_eq!(ring.fill(&mut out), 3);
        assert_eq!(&out[..6], &more[..]);
    }

    #[test]
    fn pausa_nao_consome_nem_anda_o_relogio() {
        let ring = SampleRing::new(48_000, 64);
        ring.set_paused(false);
        ring.flush(0);
        assert_eq!(ring.push(&stereo(10, 0.0)), 10);
        let mut out = vec![0.0; 20];
        assert_eq!(ring.fill(&mut out), 10);
        assert!((ring.position_secs() - 10.0 / 48_000.0).abs() < 1e-12);
        ring.set_paused(true);
        assert_eq!(ring.push(&stereo(5, 0.0)), 5);
        assert_eq!(ring.fill(&mut out), 0);
        assert!((ring.position_secs() - 10.0 / 48_000.0).abs() < 1e-12);
    }

    #[test]
    fn flush_reposiciona_o_relogio_e_descarta_o_buffer() {
        let ring = SampleRing::new(48_000, 64);
        ring.set_paused(false);
        ring.push(&stereo(30, 0.0));
        let mut out = vec![0.0; 60];
        assert_eq!(ring.fill(&mut out), 30);

        ring.flush(48_000 * 2); // seek para 2 s
        assert!((ring.position_secs() - 2.0).abs() < 1e-9);
        // O callback descarta o que sobrou (nada aqui) e o relógio segue do base.
        assert_eq!(ring.fill(&mut out), 0);
        ring.push(&stereo(48_000, 0.0)); // só cabem 64 frames no ring de teste
        let mut out = vec![0.0; 120];
        assert_eq!(ring.fill(&mut out), 60);
        assert!((ring.position_secs() - (2.0 + 60.0 / 48_000.0)).abs() < 1e-9);
    }

    /// The engine fills the ring right after a flush, before the callback comes: only what was there before is left out.
    #[test]
    fn what_comes_after_a_flush_is_heard_from_its_first_sample() {
        let ring = SampleRing::new(48_000, 64);
        ring.set_paused(false);
        let mut out = vec![0.0; 20];
        assert_eq!(ring.push(&stereo(30, 0.0)), 30);
        assert_eq!(ring.fill(&mut out), 10);
        ring.flush(48_000);
        assert_eq!(ring.position_secs(), 1.0);
        let new = stereo(40, 1000.0);
        assert_eq!(ring.push(&new), 40);
        assert_eq!(ring.position_secs(), 1.0, "none of it was heard");
        assert_eq!(ring.fill(&mut out), 10);
        assert_eq!(out, new[..20]);
        assert!((ring.position_secs() - (1.0 + 10.0 / 48_000.0)).abs() < 1e-12);
    }

    /// A pause does not keep what a flush left out: its space is needed for what comes next.
    #[test]
    fn a_flush_in_a_pause_makes_room() {
        let ring = SampleRing::new(48_000, 64);
        ring.push(&stereo(64, 0.0));
        ring.flush(0);
        assert_eq!(ring.push(&stereo(64, 1000.0)), 0);
        assert_eq!(ring.fill(&mut [0.0; 20]), 0);
        assert_eq!(ring.push(&stereo(64, 1000.0)), 64);
        ring.set_paused(false);
        let mut out = [0.0; 2];
        assert_eq!(ring.fill(&mut out), 1);
        assert_eq!(out, [1000.0, -1000.0]);
    }

    /// The window flushes when the person seeks, and the engine once it got there: with the callback in between, before or
    /// after, only what the engine put after its own is heard.
    #[test]
    fn the_flush_of_the_window_and_that_of_the_engine() {
        for callback_between in [true, false] {
            let ring = SampleRing::new(48_000, 64);
            ring.set_paused(false);
            let mut out = vec![0.0; 20];
            ring.push(&stereo(20, 0.0));
            ring.flush(48_000);
            // Of the place before, until the engine sees the command.
            ring.push(&stereo(5, 500.0));
            if callback_between {
                assert_eq!(ring.fill(&mut out), 5);
            }
            ring.flush(48_000);
            let new = stereo(30, 1000.0);
            assert_eq!(ring.push(&new), 30);
            assert_eq!(ring.fill(&mut out), 10);
            assert_eq!(out, new[..20], "{callback_between}");
            assert!((ring.position_secs() - (1.0 + 10.0 / 48_000.0)).abs() < 1e-12);
        }
    }

    /// The window read `write`, lost its turn, and only marks it after the engine flushed and filled the ring.
    #[test]
    fn a_flush_that_comes_late_does_not_bring_the_old_sound_back() {
        let ring = SampleRing::new(48_000, 64);
        ring.set_paused(false);
        ring.push(&stereo(10, 0.0));
        let late = ring.write.load(Ordering::Acquire);
        ring.push(&stereo(10, 500.0));
        ring.flush(48_000);
        let new = stereo(30, 1000.0);
        ring.push(&new);
        ring.leave_out(late);
        let mut out = vec![0.0; 20];
        assert_eq!(ring.fill(&mut out), 10);
        assert_eq!(out, new[..20]);
        assert!((ring.position_secs() - (1.0 + 10.0 / 48_000.0)).abs() < 1e-12);
    }

    #[test]
    fn eof_so_vira_fim_depois_de_drenar_e_fora_da_pausa() {
        let ring = SampleRing::new(48_000, 64);
        ring.set_paused(false);
        ring.push(&stereo(2, 0.0));
        let mut out = vec![0.0; 4];
        assert_eq!(ring.fill(&mut out), 2);
        ring.set_eof(true);
        assert!(!ring.take_ended());
        assert_eq!(ring.fill(&mut out), 0);
        assert!(ring.take_ended());
        assert!(!ring.take_ended());

        // Pausado no fim da faixa: não pode "terminar" sozinho.
        ring.set_paused(true);
        ring.set_eof(true);
        assert_eq!(ring.fill(&mut out), 0);
        assert!(!ring.take_ended());
    }

    #[test]
    fn flush_invalida_fim_pendente_da_faixa_anterior() {
        let ring = SampleRing::new(48_000, 64);
        ring.set_paused(false);
        let mut out = vec![0.0; 4];
        // Fim detectado pelo callback, e o Play da próxima faixa chega antes
        // de o motor drenar o aviso (troca de faixa rápida).
        ring.set_eof(true);
        assert_eq!(ring.fill(&mut out), 0);
        ring.flush(0);
        assert!(!ring.take_ended(), "fim da faixa antiga não pode pular a nova");
    }

    #[test]
    fn volume_e_mudo_com_clamp() {
        let ring = SampleRing::new(48_000, 8);
        ring.set_volume(0.25);
        assert_eq!(ring.gain(), (0.25, false));
        ring.set_volume(7.0);
        assert_eq!(ring.gain(), (1.0, false));
        ring.set_volume(f32::NAN);
        assert_eq!(ring.gain(), (1.0, false));
        ring.set_muted(true);
        assert_eq!(ring.gain(), (1.0, true));
    }

    #[test]
    fn conversao_de_tempo() {
        assert_eq!(secs_to_frames(2.0, 48_000), 96_000);
        assert_eq!(secs_to_frames(-1.0, 48_000), 0);
        assert_eq!(secs_to_frames(f64::NAN, 48_000), 0);
        assert_eq!(secs_to_frames(1.0, 0), 0);
        assert!((frames_to_secs(24_000, 48_000) - 0.5).abs() < 1e-12);
        assert_eq!(frames_to_secs(1, 0), 0.0);
    }
}
