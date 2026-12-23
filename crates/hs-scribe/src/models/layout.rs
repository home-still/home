use anyhow::Result;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use ort::execution_providers::CUDAExecutionProvider;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;

#[derive(Debug, Clone)]
pub struct BBox {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub confidence: f32,
    pub class_id: usize,
    pub class_name: String,
    pub unique_id: usize,
    pub read_order: f32,
}

impl BBox {
    pub fn center(&self) -> (f32, f32) {
        ((self.x1 + self.x2) / 2.0, (self.y1 + self.y2) / 2.0)
    }

    pub fn width(&self) -> f32 {
        self.x2 - self.x1
    }

    pub fn height(&self) -> f32 {
        self.y2 - self.y1
    }

    pub fn area(&self) -> f32 {
        self.width() * self.height()
    }

    pub fn overlaps(&self, other: &BBox) -> bool {
        !(self.x2 < other.x1 || self.x1 > other.x2 || self.y2 < other.y1 || self.y1 > other.y2)
    }

    pub fn iou(&self, other: &BBox) -> f32 {
        let x_overlap = (self.x2.min(other.x2) - self.x1.max(other.x1)).max(0.0);
        let y_overlap = (self.y2.min(other.y2) - self.y1.max(other.y1)).max(0.0);

        let intersection = x_overlap * y_overlap;
        let union = self.area() + other.area() - intersection;
        if union > 0.0 {
            intersection / union
        } else {
            0.0
        }
    }
}

/// PP-DocLayout-V3 class names (25 classes, from Paddle config.json label_list)
const CLASS_NAMES: [&str; 25] = [
    "abstract",          // 0
    "algorithm",         // 1
    "aside_text",        // 2
    "chart",             // 3
    "content",           // 4
    "display_formula",   // 5
    "doc_title",         // 6
    "figure_title",      // 7
    "footer",            // 8
    "footer_image",      // 9
    "footnote",          // 10
    "formula_number",    // 11
    "header",            // 12
    "header_image",      // 13
    "image",             // 14
    "inline_formula",    // 15
    "number",            // 16
    "paragraph_title",   // 17
    "reference",         // 18
    "reference_content", // 19
    "seal",              // 20
    "table",             // 21
    "text",              // 22
    "vertical_text",     // 23
    "vision_footnote",   // 24
];

pub struct LayoutDetector {
    session: Session,
    confidence_threshold: f32,
    image_input_name: String,
    im_shape_input_name: String,
    scale_input_name: String,
}

impl LayoutDetector {
    pub fn new(model_path: &str, use_cuda: bool) -> Result<Self> {
        let mut builder = Session::builder()
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        if use_cuda {
            // error_on_failure: ort logs and silently falls back to the CPU
            // provider when CUDA registration fails. `use_cuda: true` is an
            // instruction, not a preference.
            builder = builder
                .with_execution_providers([CUDAExecutionProvider::default()
                    .build()
                    .error_on_failure()])
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        } else {
            builder = super::on_cpu(builder)?;
        }

        let session = builder
            .commit_from_file(model_path)
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        // Read input names dynamically from the model
        let inputs: Vec<String> = session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();

        if inputs.len() < 3 {
            anyhow::bail!(
                "layout model has {} inputs ({inputs:?}), expected im_shape, image and scale_factor",
                inputs.len()
            );
        }

        // Expected: im_shape, image, scale_factor (order may vary)
        let im_shape_input_name = inputs
            .iter()
            .find(|n: &&String| n.contains("im_shape"))
            .cloned()
            .unwrap_or_else(|| inputs[0].clone());
        let image_input_name = inputs
            .iter()
            .find(|n: &&String| n.contains("image"))
            .cloned()
            .unwrap_or_else(|| inputs[1].clone());
        let scale_input_name = inputs
            .iter()
            .find(|n: &&String| n.contains("scale"))
            .cloned()
            .unwrap_or_else(|| inputs[2].clone());

        tracing::info!(
            "PP-DocLayout-V3 inputs: im_shape={}, image={}, scale={}",
            im_shape_input_name,
            image_input_name,
            scale_input_name,
        );

        Ok(Self {
            session,
            confidence_threshold: 0.25,
            image_input_name,
            im_shape_input_name,
            scale_input_name,
        })
    }

    pub fn detect(&mut self, image: &DynamicImage) -> Result<Vec<BBox>> {
        let (orig_w, orig_h) = image.dimensions();

        // Preprocessing: direct resize to 800×800, /255.0 only (no ImageNet norm, no letterbox)
        let resized = image.resize_exact(800, 800, FilterType::Triangle);
        let rgb = resized.to_rgb8();

        let mut array = ndarray::Array4::<f32>::zeros((1, 3, 800, 800));
        for y in 0..800u32 {
            for x in 0..800u32 {
                let pixel = rgb.get_pixel(x, y);
                array[[0, 0, y as usize, x as usize]] = pixel[0] as f32 / 255.0;
                array[[0, 1, y as usize, x as usize]] = pixel[1] as f32 / 255.0;
                array[[0, 2, y as usize, x as usize]] = pixel[2] as f32 / 255.0;
            }
        }

        let im_shape = ndarray::Array2::<f32>::from_shape_vec((1, 2), vec![800.0, 800.0])?;
        let scale_factor = ndarray::Array2::<f32>::from_shape_vec(
            (1, 2),
            vec![800.0 / orig_h as f32, 800.0 / orig_w as f32],
        )?;

        let image_val = ort::value::Value::from_array(array).map_err(|e| anyhow::anyhow!("{e}"))?;
        let im_shape_val =
            ort::value::Value::from_array(im_shape).map_err(|e| anyhow::anyhow!("{e}"))?;
        let scale_val =
            ort::value::Value::from_array(scale_factor).map_err(|e| anyhow::anyhow!("{e}"))?;

        let outputs = self
            .session
            .run(ort::inputs![
                self.im_shape_input_name.as_str() => im_shape_val,
                self.image_input_name.as_str() => image_val,
                self.scale_input_name.as_str() => scale_val
            ])
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        // Output 0: (N, 7) = [class_id, score, x1, y1, x2, y2, read_order]
        let (det_shape, det_data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow::anyhow!("{e}"))?;

        let num_dets = detection_count(det_shape)?;

        let mut bboxes = Vec::new();

        for i in 0..num_dets {
            let base = i * 7;
            if base + 6 >= det_data.len() {
                break;
            }

            let class_id_raw = det_data[base];
            let score = det_data[base + 1];
            let x1 = det_data[base + 2];
            let y1 = det_data[base + 3];
            let x2 = det_data[base + 4];
            let y2 = det_data[base + 5];
            let read_order = det_data[base + 6];

            // A NaN score must be dropped, not kept (a NaN confidence has no
            // order and breaks the sort in deduplication).
            if score.is_nan() || score < self.confidence_threshold {
                continue;
            }

            let class_id = class_index(class_id_raw)?;
            let class_name = CLASS_NAMES[class_id].to_string();

            // Keep the pre-clamp values for diagnostic logging if the
            // post-clamp bbox turns out degenerate.
            let (x1_raw, y1_raw, x2_raw, y2_raw) = (x1, y1, x2, y2);

            // Clamp to image bounds (coords are already in original space)
            let x1 = x1.max(0.0).min(orig_w as f32);
            let y1 = y1.max(0.0).min(orig_h as f32);
            let x2 = x2.max(0.0).min(orig_w as f32);
            let y2 = y2.max(0.0).min(orig_h as f32);

            // Skip zero-width / zero-height regions before they hit the
            // downstream image crop + JPEG encode. A raw output like
            // `x1 ≈ 2005, x2 ≈ 2010` on a 1900-pixel image both clamp
            // to 1900 and produce a degenerate box that the `image`
            // crate rejects with "Invalid image size (0 x N)". This
            // was the dominant source of permanent convert failures
            // pre-rc.304 — the layout model emits these occasionally
            // on pages where detected regions run past the page edge.
            if x2 <= x1 || y2 <= y1 {
                tracing::debug!(
                    class_id,
                    score,
                    x1_raw,
                    y1_raw,
                    x2_raw,
                    y2_raw,
                    orig_w,
                    orig_h,
                    "layout: skipping degenerate bbox (0-dim after clamp)"
                );
                continue;
            }

            bboxes.push(BBox {
                x1,
                y1,
                x2,
                y2,
                confidence: score,
                class_id,
                class_name,
                unique_id: bboxes.len(),
                read_order,
            });
        }

        // Sort by native read_order (ascending) — replaces XY-Cut++
        bboxes.sort_by(|a, b| a.read_order.total_cmp(&b.read_order));

        // Reassign unique_ids to match sorted order
        for (i, bbox) in bboxes.iter_mut().enumerate() {
            bbox.unique_id = i;
        }

        Ok(bboxes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bbox(x1: f32, y1: f32, x2: f32, y2: f32) -> BBox {
        BBox {
            x1,
            y1,
            x2,
            y2,
            confidence: 0.9,
            class_id: 0,
            class_name: "text".to_string(),
            unique_id: 0,
            read_order: 0.0,
        }
    }

    #[test]
    fn test_bbox_area() {
        assert!((make_bbox(0.0, 0.0, 10.0, 20.0).area() - 200.0).abs() < f32::EPSILON);
        assert!((make_bbox(5.0, 5.0, 5.0, 10.0).area() - 0.0).abs() < f32::EPSILON); // zero-width
        assert!((make_bbox(5.0, 5.0, 10.0, 5.0).area() - 0.0).abs() < f32::EPSILON);
        // zero-height
    }

    #[test]
    fn test_bbox_center() {
        let b = make_bbox(10.0, 20.0, 30.0, 40.0);
        assert_eq!(b.center(), (20.0, 30.0));
    }

    #[test]
    fn test_bbox_overlaps() {
        let a = make_bbox(0.0, 0.0, 10.0, 10.0);
        assert!(a.overlaps(&make_bbox(5.0, 5.0, 15.0, 15.0))); // overlapping
        assert!(!a.overlaps(&make_bbox(20.0, 20.0, 30.0, 30.0))); // non-overlapping
        assert!(a.overlaps(&make_bbox(10.0, 0.0, 20.0, 10.0))); // touching edge
    }

    #[test]
    fn test_bbox_iou() {
        let a = make_bbox(0.0, 0.0, 10.0, 10.0);
        // Identical → 1.0
        assert!((a.iou(&make_bbox(0.0, 0.0, 10.0, 10.0)) - 1.0).abs() < f32::EPSILON);
        // No overlap → 0.0
        assert!((a.iou(&make_bbox(20.0, 20.0, 30.0, 30.0)) - 0.0).abs() < f32::EPSILON);
        // Partial overlap: intersection 5×5=25, union 100+100-25=175
        assert!((a.iou(&make_bbox(5.0, 5.0, 15.0, 15.0)) - 25.0 / 175.0).abs() < 1e-5);
        // Zero-area box
        assert!((make_bbox(0.0, 0.0, 0.0, 0.0).iou(&a) - 0.0).abs() < f32::EPSILON);
    }
}

/// Number of detections in the model's `(N, 7)` output, or why the output
/// is not a detection table. Indexing `shape[0]` of an output with another
/// rank would panic on a model file that is not PP-DocLayout-V3.
fn detection_count(shape: &[i64]) -> Result<usize> {
    match shape {
        [n, 7] if *n >= 0 => Ok(*n as usize),
        _ => anyhow::bail!("layout model output has shape {shape:?}, expected (N, 7)"),
    }
}

/// Index into [`CLASS_NAMES`] for the class id a detection row carries. A
/// row that passed the score gate with an id outside the 25-class taxonomy
/// (or a non-integer one) comes from a model that is not PP-DocLayout-V3:
/// mapping it to a made-up class would route its region to the VLM as plain
/// text, so the page fails instead.
fn class_index(raw: f32) -> Result<usize> {
    if raw.fract() == 0.0 && raw >= 0.0 && (raw as usize) < CLASS_NAMES.len() {
        Ok(raw as usize)
    } else {
        anyhow::bail!(
            "layout model emitted class id {raw}, outside the {} PP-DocLayout-V3 classes",
            CLASS_NAMES.len()
        )
    }
}

#[cfg(test)]
mod shape_tests {
    use super::{class_index, detection_count, CLASS_NAMES};

    #[test]
    fn only_an_n_by_7_output_is_a_detection_table() {
        assert_eq!(detection_count(&[0, 7]).unwrap(), 0);
        assert_eq!(detection_count(&[12, 7]).unwrap(), 12);
        for bad in [vec![], vec![7], vec![12, 6], vec![1, 12, 7], vec![-1, 7]] {
            assert!(detection_count(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_class_id_outside_the_taxonomy_is_an_error_not_an_invented_class() {
        assert_eq!(class_index(0.0).unwrap(), 0);
        assert_eq!(class_index(22.0).unwrap(), 22);
        assert_eq!(class_index((CLASS_NAMES.len() - 1) as f32).unwrap(), 24);
        for bad in [CLASS_NAMES.len() as f32, -1.0, 3.5, f32::NAN, f32::INFINITY] {
            assert!(class_index(bad).is_err(), "{bad}");
        }
    }
}
