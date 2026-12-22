use image::{GrayImage, RgbImage};

const WINDOW: usize = 8;

/// 亮度的平均结构相似度：8×8 均匀窗口，逐像素滑动，常数取通用的 K1=0.01、K2=0.03。
pub fn ssim(left: &RgbImage, right: &RgbImage) -> f64 {
    assert_eq!(left.dimensions(), right.dimensions());
    let (left, right) = (luma(left), luma(right));
    let (width, height) = (left.width() as usize, left.height() as usize);
    let (columns, rows) = (WINDOW.min(width), WINDOW.min(height));
    let area = (columns * rows) as f64;
    let (a, b) = (left.as_raw(), right.as_raw());
    let sums = [
        table(width, height, |at| f64::from(a[at])),
        table(width, height, |at| f64::from(b[at])),
        table(width, height, |at| f64::from(a[at]).powi(2)),
        table(width, height, |at| f64::from(b[at]).powi(2)),
        table(width, height, |at| f64::from(a[at]) * f64::from(b[at])),
    ];
    let (c1, c2) = ((0.01_f64 * 255.0).powi(2), (0.03_f64 * 255.0).powi(2));
    let (mut total, mut windows) = (0.0, 0.0);
    for y in 0..=height - rows {
        for x in 0..=width - columns {
            let stride = width + 1;
            let mean = |sum: &Vec<f64>| {
                let at = |x: usize, y: usize| sum[y * stride + x];
                (at(x + columns, y + rows) - at(x, y + rows) - at(x + columns, y) + at(x, y)) / area
            };
            let [ma, mb, saa, sbb, sab] = [0, 1, 2, 3, 4].map(|index| mean(&sums[index]));
            let (va, vb, cov) = (saa - ma * ma, sbb - mb * mb, sab - ma * mb);
            total += ((2.0 * ma * mb + c1) * (2.0 * cov + c2))
                / ((ma * ma + mb * mb + c1) * (va + vb + c2));
            windows += 1.0;
        }
    }
    total / windows
}

fn luma(picture: &RgbImage) -> GrayImage {
    GrayImage::from_fn(picture.width(), picture.height(), |x, y| {
        let [r, g, b] = picture.get_pixel(x, y).0.map(f64::from);
        image::Luma([(0.299 * r + 0.587 * g + 0.114 * b).round() as u8])
    })
}

/// 积分图，四周多一行一列 0。
fn table(width: usize, height: usize, value: impl Fn(usize) -> f64) -> Vec<f64> {
    let stride = width + 1;
    let mut sums = vec![0.0; stride * (height + 1)];
    for y in 0..height {
        let mut row = 0.0;
        for x in 0..width {
            row += value(y * width + x);
            sums[(y + 1) * stride + x + 1] = sums[y * stride + x + 1] + row;
        }
    }
    sums
}
