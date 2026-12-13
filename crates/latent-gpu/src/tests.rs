//! Tests for GPU rendering pipeline.

#[cfg(test)]
mod tests {
    use crate::{GpuContext, GpuRenderer};
    use std::sync::Arc;

    #[tokio::test]
    async fn gpu_context_creation() {
        // This test will be skipped if no GPU is available
        let result = GpuContext::new().await;
        if let Ok(ctx) = result {
            let info = ctx.adapter_info();
            println!("GPU adapter: {} ({:?})", info.name, info.backend);
        } else {
            println!("No GPU available, skipping test");
        }
    }

    #[tokio::test]
    async fn gpu_aces_transform() {
        let ctx = match GpuContext::new().await {
            Ok(ctx) => Arc::new(ctx),
            Err(_) => {
                println!("No GPU available, skipping test");
                return;
            }
        };

        let renderer = GpuRenderer::new(ctx).expect("Failed to create GPU renderer");

        // Test with a simple 2x2 image (grey 0.18)
        let input = vec![0.18f32; 12]; // 4 pixels * 3 channels
        let gain = 1.0;
        let reference_white = 1.0;

        let output = renderer
            .process_aces(&input, gain, reference_white)
            .expect("GPU processing failed");

        assert_eq!(output.len(), 12);
        
        // All pixels should have the same value (neutral grey)
        let expected = output[0];
        for &v in &output {
            assert!((v - expected).abs() < 1e-5, "Non-uniform output: {:?}", output);
        }

        // The output should be in [0, 1] range
        for &v in &output {
            assert!((0.0..=1.0).contains(&v), "Value out of range: {}", v);
        }

        println!("GPU ACES output for 0.18 grey: {:?}", &output[..3]);
    }

    #[tokio::test]
    async fn gpu_srgb_encoding() {
        let ctx = match GpuContext::new().await {
            Ok(ctx) => Arc::new(ctx),
            Err(_) => {
                println!("No GPU available, skipping test");
                return;
            }
        };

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
        assert!(expected > 100 && expected < 130, "Unexpected sRGB value: {}", expected);

        println!("GPU sRGB output for 0.18 linear: {}", expected);
    }
}
