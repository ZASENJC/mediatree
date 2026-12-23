use image::RgbImage;

/// 权重的小数位数。
const BITS: u32 = 22;

/// 缩小图片，算法与 Pillow 的 `LANCZOS` 相同：先横后纵，权重取定点数，每一遍都舍入到 8 位。
///
/// `image` 的缩放舍入方式不同，噪点多的图片压缩后差别会放大。
pub fn shrink(picture: &RgbImage, width: u32, height: u32) -> RgbImage {
    let columns = windows(picture.width(), width);
    let narrow = RgbImage::from_fn(width, picture.height(), |x, y| {
        let row = &picture.as_raw()[picture.width() as usize * 3 * y as usize..];
        sum(row, 3, &columns[x as usize])
    });
    let stride = width as usize * 3;
    let rows = windows(picture.height(), height);
    RgbImage::from_fn(width, height, |x, y| {
        let column = &narrow.as_raw()[x as usize * 3..];
        sum(column, stride, &rows[y as usize])
    })
}

/// 输出的一个像素取自哪一段输入，各占多少。
struct Window {
    start: usize,
    weights: Vec<i32>,
}

fn windows(from: u32, to: u32) -> Vec<Window> {
    let scale = f64::from(from) / f64::from(to);
    let stretch = scale.max(1.0);
    let window = |index: u32| {
        let center = (f64::from(index) + 0.5) * scale;
        let start = (center - 3.0 * stretch + 0.5).max(0.0) as u32;
        let end = ((center + 3.0 * stretch + 0.5) as u32).min(from);
        let weights = (start..end).map(|at| lanczos((f64::from(at) + 0.5 - center) / stretch));
        let weights: Vec<f64> = weights.collect();
        let total: f64 = weights.iter().sum();
        let fixed = |weight: &f64| (weight / total * f64::from(1 << BITS)).round() as i32;
        Window {
            start: start as usize,
            weights: weights.iter().map(fixed).collect(),
        }
    };
    (0..to).map(window).collect()
}

fn lanczos(x: f64) -> f64 {
    let sinc = |x: f64| {
        let angle = x * std::f64::consts::PI;
        if x == 0.0 {
            1.0
        } else {
            angle.sin() / angle
        }
    };
    if (-3.0..3.0).contains(&x) {
        sinc(x) * sinc(x / 3.0)
    } else {
        0.0
    }
}

/// `samples` 里每隔 `stride` 个字节是下一个像素。
fn sum(samples: &[u8], stride: usize, window: &Window) -> image::Rgb<u8> {
    let mut sums = [1 << (BITS - 1); 3];
    let pixels = samples[window.start * stride..].chunks(stride);
    for (pixel, weight) in pixels.zip(&window.weights) {
        for (sum, sample) in sums.iter_mut().zip(pixel) {
            *sum += i32::from(*sample) * weight;
        }
    }
    image::Rgb(sums.map(|sum| (sum >> BITS).clamp(0, 255) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_is_the_one_pillow_computes() {
        let picture = RgbImage::from_fn(23, 17, |x, y| {
            let samples = [x * 37 + y * 91, x * x * 5 + y * 13, x * y * 7];
            image::Rgb(samples.map(|sample| (sample % 256) as u8))
        });
        // `Image.resize((5, 4), Image.LANCZOS).tobytes()`
        let pillow = [
            112, 56, 20, 122, 125, 83, 123, 129, 105, 122, 124, 114, 129, 137, 97, 127, 108, 84,
            116, 142, 163, 122, 113, 138, 123, 113, 134, 125, 136, 129, 138, 161, 110, 127, 132,
            141, 116, 142, 127, 122, 138, 135, 122, 107, 121, 134, 178, 107, 138, 117, 126, 125,
            111, 140, 117, 117, 134, 120, 115, 117,
        ];
        assert_eq!(shrink(&picture, 5, 4).as_raw()[..], pillow);
    }
}
