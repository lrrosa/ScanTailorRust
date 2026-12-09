//! Spreading labeled seeds over a mask (`InfluenceMap`): every black pixel of the mask that a
//! seed reaches through the mask takes the label of the nearest seed (in steps of 8-connected
//! moves, an approximation of the euclidean distance of the original).

use std::collections::VecDeque;

use crate::BinaryImage;

/// `labels`: one per pixel, row by row, 0 where there is no seed. Pixels black in `mask` that
/// are connected to a seed through black pixels of `mask` get the label of the nearest seed.
pub fn spread_labels(labels: &mut [u32], mask: &BinaryImage) {
    let (w, h) = (mask.width() as usize, mask.height() as usize);
    assert_eq!(labels.len(), w * h);
    let mut queue: VecDeque<usize> = (0..w * h).filter(|&i| labels[i] != 0).collect();
    while let Some(i) = queue.pop_front() {
        let (x, y) = (i % w, i / w);
        let label = labels[i];
        for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
            for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                let j = ny * w + nx;
                if labels[j] == 0 && mask.get(nx as u32, ny as u32) {
                    labels[j] = label;
                    queue.push_back(j);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BWColor, Rect};

    #[test]
    fn nearest_seed_wins_within_the_mask() {
        let mut mask = BinaryImage::new(20, 3);
        mask.fill_rect(Rect::new(0, 1, 20, 1), BWColor::Black);
        let mut labels = vec![0u32; 60];
        labels[20] = 1; // (0, 1)
        labels[20 + 19] = 2; // (19, 1)
        spread_labels(&mut labels, &mask);
        assert_eq!(labels[20 + 5], 1);
        assert_eq!(labels[20 + 14], 2);
        // Off the mask: untouched.
        assert_eq!(labels[5], 0);
    }
}
