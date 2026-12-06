//! Connected component labeling (`ConnectivityMap`, `ConnCompEraser`).

use crate::binary::{BinaryImage, Connectivity};
use crate::geom::Rect;

/// Labels of black pixels: 0 for white, 1..=count for components.
#[derive(Clone, Debug)]
pub struct ConnectivityMap {
    pub width: u32,
    pub height: u32,
    pub labels: Vec<u32>,
    pub count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Component {
    pub label: u32,
    pub rect: Rect,
    pub pixels: u32,
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        let p = parent[x as usize];
        parent[x as usize] = parent[p as usize];
        x = p;
    }
    x
}

fn union(parent: &mut [u32], a: u32, b: u32) {
    let ra = find(parent, a);
    let rb = find(parent, b);
    if ra != rb {
        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
        parent[hi as usize] = lo;
    }
}

impl ConnectivityMap {
    /// Two-pass union-find labeling.
    pub fn new(img: &BinaryImage, conn: Connectivity) -> Self {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let px = img.to_bytes();
        let mut labels = vec![0u32; w * h];
        let mut parent: Vec<u32> = vec![0];
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if px[i] == 0 {
                    continue;
                }
                let mut nbs = [0u32; 4];
                let mut n = 0;
                if x > 0 && labels[i - 1] != 0 {
                    nbs[n] = labels[i - 1];
                    n += 1;
                }
                if y > 0 {
                    if labels[i - w] != 0 {
                        nbs[n] = labels[i - w];
                        n += 1;
                    }
                    if conn == Connectivity::Conn8 {
                        if x > 0 && labels[i - w - 1] != 0 {
                            nbs[n] = labels[i - w - 1];
                            n += 1;
                        }
                        if x + 1 < w && labels[i - w + 1] != 0 {
                            nbs[n] = labels[i - w + 1];
                            n += 1;
                        }
                    }
                }
                if n == 0 {
                    let l = parent.len() as u32;
                    parent.push(l);
                    labels[i] = l;
                } else {
                    let l = nbs[..n].iter().copied().min().unwrap();
                    labels[i] = l;
                    for &o in &nbs[..n] {
                        union(&mut parent, l, o);
                    }
                }
            }
        }
        // Compact labels to 1..=count.
        let mut remap = vec![0u32; parent.len()];
        let mut count = 0u32;
        for l in 1..parent.len() as u32 {
            let r = find(&mut parent, l);
            if r == l {
                count += 1;
                remap[l as usize] = count;
            }
        }
        for l in 1..parent.len() as u32 {
            let r = find(&mut parent, l);
            remap[l as usize] = remap[r as usize];
        }
        for v in labels.iter_mut() {
            *v = remap[*v as usize];
        }
        Self {
            width: w as u32,
            height: h as u32,
            labels,
            count,
        }
    }

    pub fn label(&self, x: u32, y: u32) -> u32 {
        self.labels[y as usize * self.width as usize + x as usize]
    }

    /// Bounding boxes and pixel counts, indexed by `label - 1`.
    pub fn components(&self) -> Vec<Component> {
        let n = self.count as usize;
        let mut l = vec![i32::MAX; n];
        let mut t = vec![i32::MAX; n];
        let mut r = vec![i32::MIN; n];
        let mut b = vec![i32::MIN; n];
        let mut px = vec![0u32; n];
        let w = self.width as usize;
        for (i, &lab) in self.labels.iter().enumerate() {
            if lab == 0 {
                continue;
            }
            let k = lab as usize - 1;
            let x = (i % w) as i32;
            let y = (i / w) as i32;
            l[k] = l[k].min(x);
            t[k] = t[k].min(y);
            r[k] = r[k].max(x);
            b[k] = b[k].max(y);
            px[k] += 1;
        }
        (0..n)
            .map(|k| Component {
                label: k as u32 + 1,
                rect: Rect::from_ltrb(l[k], t[k], r[k] + 1, b[k] + 1),
                pixels: px[k],
            })
            .collect()
    }
}

/// Connected components of the black pixels of an image.
pub fn find_components(img: &BinaryImage, conn: Connectivity) -> (ConnectivityMap, Vec<Component>) {
    let map = ConnectivityMap::new(img, conn);
    let comps = map.components();
    (map, comps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BWColor;

    #[test]
    fn counts_components() {
        let mut img = BinaryImage::new(20, 10);
        img.fill_rect(Rect::new(0, 0, 3, 3), BWColor::Black);
        img.fill_rect(Rect::new(10, 2, 4, 2), BWColor::Black);
        img.set(3, 3, true); // diagonal neighbour of the first square
        let (_, c4) = find_components(&img, Connectivity::Conn4);
        let (_, c8) = find_components(&img, Connectivity::Conn8);
        assert_eq!(c4.len(), 3);
        assert_eq!(c8.len(), 2);
        let big = c8.iter().find(|c| c.pixels == 10).unwrap();
        assert_eq!(big.rect, Rect::new(0, 0, 4, 4));
    }
}
