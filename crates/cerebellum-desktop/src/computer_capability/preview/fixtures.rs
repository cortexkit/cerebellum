use super::*;

pub fn preview_jpeg(size: [u32; 2], jpeg: Vec<u8>) -> PreviewJpeg {
    PreviewJpeg { size, jpeg }
}

pub fn preview_request(
    agent: String,
    target: ProcessGrant,
    window: PreviewWindow,
    app: String,
    backing_scale: f64,
) -> PreviewRequest {
    PreviewRequest {
        agent,
        target,
        window,
        app,
        backing_scale,
        icon_path: None,
        label: None,
    }
}

pub trait PreviewWindowFixture {
    fn new(id: u32, bounds: [f64; 4]) -> Option<PreviewWindow>;
    fn id(&self) -> u32;
}

impl PreviewWindowFixture for PreviewWindow {
    fn new(id: u32, bounds: [f64; 4]) -> Option<PreviewWindow> {
        Self::new(id, bounds)
    }
    fn id(&self) -> u32 {
        self.id
    }
}

pub trait PreviewPlaneFixture {
    fn new(
        capturer: Arc<dyn PreviewCapturer>,
        capture_admitted: bool,
        frontmost: super::super::cursor::FrontmostWindow,
        bundle: super::super::cursor::BundlePath,
    ) -> Self;
    fn running(&self) -> Option<&Arc<PreviewWorker>>;
    fn with_visibility(self, read: WindowVisibilityRead) -> Self;
}

impl PreviewPlaneFixture for PreviewPlane {
    fn new(
        capturer: Arc<dyn PreviewCapturer>,
        capture_admitted: bool,
        frontmost: super::super::cursor::FrontmostWindow,
        bundle: super::super::cursor::BundlePath,
    ) -> Self {
        Self::new(capturer, capture_admitted, frontmost, bundle)
    }
    fn running(&self) -> Option<&Arc<PreviewWorker>> {
        self.running()
    }
    fn with_visibility(self, read: WindowVisibilityRead) -> Self {
        self.with_visibility(read)
    }
}

pub trait PreviewWorkerFixture {
    fn is_shown(&self, agent: &str) -> bool;
    fn spawn_counting(
        output: Arc<super::super::cursor::Coordinator>,
        capturer: Arc<dyn PreviewCapturer>,
        capture_admitted: bool,
        gauges: &'static PreviewGauges,
    ) -> Self;
    fn show(&self, request: PreviewRequest) -> ShowOutcome;
    fn hide(&self, agent: &str);
    fn action_started(&self, agent: &str);
    fn action_settled(&self, agent: &str);
    fn wait_until_idle(&self);
}

impl PreviewWorkerFixture for PreviewWorker {
    fn is_shown(&self, agent: &str) -> bool {
        self.is_shown(agent)
    }
    fn spawn_counting(
        output: Arc<super::super::cursor::Coordinator>,
        capturer: Arc<dyn PreviewCapturer>,
        capture_admitted: bool,
        gauges: &'static PreviewGauges,
    ) -> Self {
        Self::spawn_counting(output, capturer, capture_admitted, gauges)
    }
    fn show(&self, request: PreviewRequest) -> ShowOutcome {
        self.show(request)
    }
    fn hide(&self, agent: &str) {
        self.hide(agent);
    }
    fn action_started(&self, agent: &str) {
        self.action_started(agent);
    }
    fn action_settled(&self, agent: &str) {
        self.action_settled(agent);
    }
    fn wait_until_idle(&self) {
        self.wait_until_idle();
    }
}

pub trait PreviewGaugesFixture {
    fn new() -> Self;
    fn capture_requests(&self) -> u64;
    fn frames_written(&self) -> u64;
}

impl PreviewGaugesFixture for PreviewGauges {
    fn new() -> Self {
        Self::new()
    }
    fn capture_requests(&self) -> u64 {
        self.capture_requests()
    }
    fn frames_written(&self) -> u64 {
        self.frames_written()
    }
}
