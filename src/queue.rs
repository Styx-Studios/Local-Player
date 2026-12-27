//! Lógica pura da playlist (avançar/voltar), separada da UI para ser testável.
//!
//! Sem wrap-around: no fim da lista o player para; no começo, "anterior"
//! reinicia a faixa atual (a UI decide).

use std::collections::HashSet;
use std::hash::Hash;

/// Adds to `list` what of `more` is not there yet, in order. A folder may have tens of thousands of files, and the list
/// as many: each one is looked up, not compared with all the others.
pub fn add_new<T: Clone + Eq + Hash>(list: &mut Vec<T>, more: impl IntoIterator<Item = T>) {
    let mut there: HashSet<T> = list.iter().cloned().collect();
    list.extend(more.into_iter().filter(|new| there.insert(new.clone())));
}

/// Próxima faixa depois de `current`, se existir.
pub fn next_index(len: usize, current: usize) -> Option<usize> {
    if current + 1 < len { Some(current + 1) } else { None }
}

/// Faixa anterior, se existir (no índice 0 a UI reinicia a atual).
pub fn prev_index(len: usize, current: usize) -> Option<usize> {
    if current > 0 && current < len { Some(current - 1) } else { None }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        static COMPARED: Cell<usize> = const { Cell::new(0) };
    }

    /// A file that counts how many times it is compared with another.
    #[derive(Clone, Debug)]
    struct Counted(usize);

    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            COMPARED.set(COMPARED.get() + 1);
            self.0 == other.0
        }
    }

    impl Eq for Counted {}

    impl Hash for Counted {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    /// Half of the folder is in the list already, and one file comes twice.
    #[test]
    fn a_large_folder_does_not_compare_each_file_with_all() {
        const FILES: usize = 20_000;
        let mut list: Vec<Counted> = (0..FILES).map(Counted).collect();
        add_new(&mut list, (FILES / 2..FILES * 3 / 2).chain([FILES]).map(Counted));
        let compared = COMPARED.get();
        assert!(list.iter().map(|file| file.0).eq(0..FILES * 3 / 2), "in order, and each one once");
        assert!(compared < FILES * 4, "{compared} comparisons");
    }

    #[test]
    fn avanca_ate_o_fim_sem_dar_a_volta() {
        assert_eq!(next_index(3, 0), Some(1));
        assert_eq!(next_index(3, 1), Some(2));
        assert_eq!(next_index(3, 2), None);
        assert_eq!(next_index(0, 0), None);
        assert_eq!(next_index(1, 0), None);
    }

    #[test]
    fn volta_ate_o_primeiro() {
        assert_eq!(prev_index(3, 2), Some(1));
        assert_eq!(prev_index(3, 1), Some(0));
        assert_eq!(prev_index(3, 0), None);
        assert_eq!(prev_index(0, 0), None);
    }
}
