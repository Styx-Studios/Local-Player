//! Estado do transporte (máquina de estados pura, testável sem UI nem áudio).

/// O que o motor está fazendo agora.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    /// Sem faixa aberta (nada decodifica nem consome).
    #[default]
    Stopped,
    /// Consumindo amostras (o relógio mestre anda).
    Playing,
    /// Faixa aberta, mas o callback não consome (posição congelada).
    Paused,
}

impl Transport {
    pub fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_tocando_o_relogio_anda() {
        assert!(Transport::Playing.is_playing());
        assert!(!Transport::Paused.is_playing());
        assert!(!Transport::Stopped.is_playing());
    }
}
