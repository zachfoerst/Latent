//! Tests for GPU rendering pipeline.

#[cfg(test)]
mod tests {
    use crate::{GpuContext, GpuRenderer};
    use std::sync::Arc;

    #[tokio::test]
    async fn gpu_context_creation() {
        let ctx = GpuContext::new().await.expect("GPU adapter required");
        println!("GPU adapter: {:?}", ctx.adapter_info());
    }

    #[tokio::test]
    async fn gpu_aces_transform() {
        let ctx = Arc::new(GpuContext::new().await.expect("GPU adapter required"));
        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");

        let input = [
            0.18, 0.18, 0.18, 0.04, 0.002, 0.0, 1., 0., 0., 0., 1., 0., 0., 0., 1.,
        ];
        let output = renderer.process_aces(&input, 2.0, 1.0).unwrap();
        assert_eq!(output.len(), input.len());
        let tone = latent_color::DisplayTransform {
            exposure_stops: 1.0,
            ..Default::default()
        };
        let mut expected = [0.0; 15];
        tone.apply_slice(&input, &mut expected);
        for (actual, target) in output.iter().zip(expected) {
            assert!((actual - target).abs() < 1e-4, "{actual} vs {target}");
        }
        assert!(renderer.process_aces(&[], 1., 1.).unwrap().is_empty());
        assert!(renderer.process_aces(&input[..4], 1., 1.).is_err());
    }

    #[tokio::test]
    async fn gpu_srgb_encoding() {
        let ctx = Arc::new(GpuContext::new().await.expect("GPU adapter required"));
        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");

        // Test with display-linear grey (0.18)
        let input = vec![0.18f32; 12]; // 4 pixels * 3 channels

        let output = renderer.encode_srgb(&input).expect("GPU encoding failed");

        assert_eq!(output.len(), 12); // 4 pixels * 3 bytes

        // sRGB encoding of 0.18 should be around 118 (0.461 * 255)
        let expected = output[0];
        for &v in &output {
            assert_eq!(v, expected, "Non-uniform output");
        }

        // Should be in valid sRGB range
        assert!(
            expected > 100 && expected < 130,
            "Unexpected sRGB value: {}",
            expected
        );

        println!("GPU sRGB output for 0.18 linear: {}", expected);
    }

    #[tokio::test]
    async fn resident_scene_matches_band_edit_and_reuses_the_upload() {
        let ctx = Arc::new(GpuContext::new().await.expect("GPU adapter required"));
        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");
        let src = [
            0.18, 0.18, 0.18, 0.04, 0.002, 0.0, 1., 0., 0., 0., 1., 0., 0., 0., 1.,
        ];
        let mut edits = crate::EditUniforms::identity();
        edits.gain = 1.4;
        edits.saturation = 1.1;

        let mut band = src;
        renderer
            .process_band_edited(&mut band, &edits)
            .expect("band path");
        let mut resident = [0.0f32; 15];
        renderer
            .process_resident_scene(&src, &mut resident, &edits, 7)
            .expect("resident path");
        for (actual, target) in resident.iter().zip(band.iter()) {
            assert!((actual - target).abs() < 1e-5, "{actual} vs {target}");
        }

        edits.gain = 0.6;
        let mut reused = [0.0f32; 15];
        renderer
            .process_resident_scene(&src, &mut reused, &edits, 7)
            .expect("resident reuse");
        let mut expected = src;
        renderer
            .process_band_edited(&mut expected, &edits)
            .expect("band path");
        for (actual, target) in reused.iter().zip(expected.iter()) {
            assert!((actual - target).abs() < 1e-5, "{actual} vs {target}");
        }
    }
}
