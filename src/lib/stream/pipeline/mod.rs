pub mod fake_pipeline;
pub mod onvif_pipeline;
pub mod qr_pipeline;
pub mod redirect_pipeline;
pub mod runner;
#[cfg(target_os = "linux")]
pub mod v4l_pipeline;

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use enum_dispatch::enum_dispatch;
use gst::prelude::*;
use tracing::*;

use crate::{
    stream::{
        gst::utils::wait_for_element_state_async,
        rtsp::rtsp_server::RTSPServer,
        sink::{Sink, SinkInterface},
    },
    video::types::VideoSourceType,
    video_stream::types::VideoAndStreamInformation,
};

use fake_pipeline::FakePipeline;
use onvif_pipeline::OnvifPipeline;
use qr_pipeline::QrPipeline;
use redirect_pipeline::RedirectPipeline;
use runner::PipelineRunner;

#[cfg(target_os = "linux")]
use v4l_pipeline::V4lPipeline;

#[enum_dispatch]
pub trait PipelineGstreamerInterface {
    fn is_running(&self) -> bool;
}

#[enum_dispatch(PipelineGstreamerInterface)]
#[derive(Debug)]
pub enum Pipeline {
    #[cfg(target_os = "linux")]
    V4l(V4lPipeline),
    Fake(FakePipeline),
    QR(QrPipeline),
    Onvif(OnvifPipeline),
    Redirect(RedirectPipeline),
}

impl Pipeline {
    pub fn inner_state_mut(&mut self) -> &mut PipelineState {
        match self {
            #[cfg(target_os = "linux")]
            Pipeline::V4l(pipeline) => &mut pipeline.state,
            Pipeline::Fake(pipeline) => &mut pipeline.state,
            Pipeline::QR(pipeline) => &mut pipeline.state,
            Pipeline::Onvif(pipeline) => &mut pipeline.state,
            Pipeline::Redirect(pipeline) => &mut pipeline.state,
        }
    }

    pub fn inner_state_as_ref(&self) -> &PipelineState {
        match self {
            #[cfg(target_os = "linux")]
            Pipeline::V4l(pipeline) => &pipeline.state,
            Pipeline::Fake(pipeline) => &pipeline.state,
            Pipeline::QR(pipeline) => &pipeline.state,
            Pipeline::Onvif(pipeline) => &pipeline.state,
            Pipeline::Redirect(pipeline) => &pipeline.state,
        }
    }

    #[instrument(level = "debug", skip_all)]
    pub fn try_new(
        video_and_stream_information: &VideoAndStreamInformation,
        pipeline_id: &Arc<uuid::Uuid>,
    ) -> Result<Self> {
        let pipeline_state: PipelineState =
            PipelineState::try_new(video_and_stream_information, pipeline_id)?;
        Ok(match &video_and_stream_information.video_source {
            VideoSourceType::Gst(video_source_gst) => match video_source_gst.source {
                crate::video::video_source_gst::VideoSourceGstType::Local(_) => todo!(),
                crate::video::video_source_gst::VideoSourceGstType::Fake(_) => {
                    Pipeline::Fake(FakePipeline {
                        state: pipeline_state,
                    })
                }
                crate::video::video_source_gst::VideoSourceGstType::QR(_) => {
                    Pipeline::QR(QrPipeline {
                        state: pipeline_state,
                    })
                }
            },
            #[cfg(target_os = "linux")]
            VideoSourceType::Local(_) => Pipeline::V4l(V4lPipeline {
                state: pipeline_state,
            }),
            #[cfg(not(target_os = "linux"))]
            VideoSourceType::Local(_) => unreachable!("Local is only supported on linux"),
            VideoSourceType::Onvif(_) => Pipeline::Onvif(OnvifPipeline {
                state: pipeline_state,
            }),
            VideoSourceType::Redirect(_) => Pipeline::Redirect(RedirectPipeline {
                state: pipeline_state,
            }),
        })
    }

    #[instrument(level = "debug", skip(self), fields(sink = %sink))]
    pub async fn add_sink(&mut self, sink: Sink) -> Result<()> {
        self.inner_state_mut().add_sink(sink).await
    }

    #[instrument(level = "debug", skip(self))]
    pub async fn remove_sink(&mut self, sink_id: &uuid::Uuid) -> Result<()> {
        self.inner_state_mut().remove_sink(sink_id)
    }
}

#[derive(Debug)]
pub struct PipelineState {
    pub pipeline_id: Arc<uuid::Uuid>,
    pub pipeline: gst::Pipeline,
    pub video_tee: Option<gst::Element>,
    pub rtp_tee: Option<gst::Element>,
    pub sinks: HashMap<uuid::Uuid, Sink>,
    pub pipeline_runner: PipelineRunner,
}

pub const PIPELINE_RTP_TEE_NAME: &str = "RTPTee";
pub const PIPELINE_VIDEO_TEE_NAME: &str = "VideoTee";
pub const PIPELINE_FILTER_NAME: &str = "Filter";

impl PipelineState {
    #[instrument(level = "debug", skip_all)]
    pub fn try_new(
        video_and_stream_information: &VideoAndStreamInformation,
        pipeline_id: &Arc<uuid::Uuid>,
    ) -> Result<Self> {
        let pipeline = match &video_and_stream_information.video_source {
            VideoSourceType::Gst(video) => match video.source {
                crate::video::video_source_gst::VideoSourceGstType::Local(_) => todo!(),
                crate::video::video_source_gst::VideoSourceGstType::Fake(_) => {
                    FakePipeline::try_new(pipeline_id, video_and_stream_information)
                }
                crate::video::video_source_gst::VideoSourceGstType::QR(_) => {
                    QrPipeline::try_new(pipeline_id, video_and_stream_information)
                }
            },
            #[cfg(target_os = "linux")]
            VideoSourceType::Local(_) => {
                V4lPipeline::try_new(pipeline_id, video_and_stream_information)
            }
            #[cfg(not(target_os = "linux"))]
            VideoSourceType::Local(_) => {
                unreachable!("Local source only supported on linux");
            }
            VideoSourceType::Onvif(_) => {
                OnvifPipeline::try_new(pipeline_id, video_and_stream_information)
            }
            VideoSourceType::Redirect(_) => {
                RedirectPipeline::try_new(pipeline_id, video_and_stream_information)
            }
        }?;

        let video_tee = pipeline.by_name(&format!("{PIPELINE_VIDEO_TEE_NAME}-{pipeline_id}"));

        let rtp_tee = pipeline.by_name(&format!("{PIPELINE_RTP_TEE_NAME}-{pipeline_id}"));

        let pipeline_runner =
            PipelineRunner::try_new(&pipeline, pipeline_id, false, video_and_stream_information)?;

        pipeline.debug_to_dot_file_with_ts(
            gst::DebugGraphDetails::all(),
            format!("pipeline-{pipeline_id}-created"),
        );

        Ok(Self {
            pipeline_id: pipeline_id.clone(),
            pipeline,
            video_tee,
            rtp_tee,
            sinks: Default::default(),
            pipeline_runner,
        })
    }

    /// Links the sink pad from the given Sink to this Pipeline's Tee element
    #[instrument(level = "debug", skip_all)]
    pub async fn add_sink(&mut self, mut sink: Sink) -> Result<()> {
        let pipeline_id = &self.pipeline_id;

        // Request a new src pad for the used Tee
        // Note: Here we choose if the sink will receive a Video or RTP packages
        let tee = match sink {
            Sink::Image(_) | Sink::Zenoh(_) | Sink::Rtsp(_) => &self.video_tee,
            Sink::Udp(_) | Sink::WebRTC(_) => &self.rtp_tee,
        };

        let Some(tee) = tee else {
            return Err(anyhow!("No Tee for this kind of Pipeline"));
        };

        let tee_src_pad = tee.request_pad_simple("src_%u").context(format!(
            "Failed requesting src pad for Tee of the pipeline {pipeline_id}"
        ))?;
        debug!("Got tee's src pad {:#?}", tee_src_pad.name());

        // Link the Sink
        let pipeline = &self.pipeline;
        let start_before_link = matches!(sink, Sink::WebRTC(_));

        // WebRTC negotiates as soon as codec-preferences are set in link(), so
        // the pipeline must publish fixed upstream RTP caps before the sink is
        // linked and allowed to build codec-preferences.
        if start_before_link {
            let rtp_caps_ready = async {
                ensure_pipeline_playing(pipeline, pipeline_id)
                    .await
                    .context(format!(
                        "Failed starting Pipeline {pipeline_id} before WebRTC link"
                    ))?;
                let tee_sink = tee
                    .static_pad("sink")
                    .context(format!("No sink pad for RTP tee of Pipeline {pipeline_id}"))?;
                wait_for_rtp_caps(&tee_sink).await
            };
            if let Err(error) = rtp_caps_ready.await {
                tee.release_request_pad(&tee_src_pad);
                return Err(error);
            }
        }

        sink.link(pipeline, pipeline_id, tee_src_pad)?;
        let sink_id = &sink.get_id();

        // Start the pipeline if not playing yet
        if !start_before_link
            && let Err(error) = ensure_pipeline_playing(pipeline, pipeline_id).await
        {
            let _ = pipeline.set_state(gst::State::Null);
            sink.unlink(pipeline, pipeline_id)?;
            return Err(anyhow!(
                "Failed setting Pipeline {pipeline_id} to Playing state. Reason: {error:?}"
            ));
        }

        if let Sink::Rtsp(sink) = &sink {
            // If the factory already exists (lazy-resume recreation), skip
            // factory teardown/creation -- the existing factory and its
            // connected clients will keep using the shared Arcs.
            if RTSPServer::has_factory(&sink.path()) {
                debug!(
                    "RTSP factory for {:?} already mounted, reusing for recreated pipeline",
                    sink.path()
                );
            } else if let Some(video_tee) = &self.video_tee {
                let caps = video_tee
                    .static_pad("sink")
                    .and_then(|p| p.current_caps())
                    .or_else(|| {
                        let filter_name = format!("{PIPELINE_FILTER_NAME}-{}", self.pipeline_id);
                        pipeline
                            .by_name(&filter_name)
                            .and_then(|f| f.property::<Option<gst::Caps>>("caps"))
                    })
                    .context("Failed to get caps for RTSP sink")?;

                debug!("RTSP video caps: {:#?}", caps.to_string());

                let _ = RTSPServer::stop_pipeline(&sink.path());

                RTSPServer::add_pipeline(
                    &sink.scheme(),
                    &sink.path(),
                    sink.rtsp_appsrc(),
                    sink.pts_offset(),
                    &caps,
                    sink.flow_handle(),
                )?;

                RTSPServer::start_pipeline(&sink.path())?;
            }
        }

        // Skipping ImageSink synchronization because it goes to some wrong state,
        // and all other sinks need it to work without freezing when dynamically
        // added.
        if !matches!(&sink, Sink::Image(..))
            && let Err(error) = pipeline.sync_children_states()
        {
            error!("Failed to synchronize children states. Reason: {error:?}");
        }

        // Start the sink's own sub-pipeline runner
        if let Err(error) = sink.start() {
            warn!("Failed to start sink {sink_id}: {error:?}");
        }

        self.sinks.insert(**sink_id, sink);

        Ok(())
    }

    /// Unlinks the src pad from this Sink from the given sink pad of a Tee element
    ///
    /// Important notes about pad unlinking: [here](https://gstreamer.freedesktop.org/documentation/application-development/advanced/pipeline-manipulation.html?gi-language=c#dynamically-changing-the-pipeline)
    #[instrument(level = "info", skip_all)]
    pub fn remove_sink(&mut self, sink_id: &uuid::Uuid) -> Result<()> {
        let pipeline_id = &self.pipeline_id;

        let pipeline = &self.pipeline;
        pipeline.debug_to_dot_file_with_ts(
            gst::DebugGraphDetails::all(),
            format!("pipeline-{pipeline_id}-sink-{sink_id}-before-removing"),
        );

        let sink = self.sinks.remove(sink_id).context(format!(
            "Sink {sink_id} not found in Pipeline {pipeline_id}"
        ))?;

        // Unlink Nulls the session. Do not post EOS first: that is forwarded
        // to the session bus watcher and kills the runner an instant before
        // `shutdown_session` would have stopped it.
        sink.unlink(pipeline, pipeline_id)?;

        if let Sink::Rtsp(sink) = &sink {
            if sink.should_preserve_factory() {
                debug!(
                    "RTSP factory for {:?} preserved across lazy recreation",
                    sink.path()
                );
            } else {
                RTSPServer::stop_pipeline(&sink.path())?;
            }
        }

        pipeline.debug_to_dot_file_with_ts(
            gst::DebugGraphDetails::all(),
            format!("pipeline-{pipeline_id}-sink-{sink_id}-after-removing"),
        );

        Ok(())
    }
}

async fn ensure_pipeline_playing(pipeline: &gst::Pipeline, pipeline_id: &uuid::Uuid) -> Result<()> {
    if pipeline.current_state() != gst::State::Playing
        && let Err(error) = pipeline.set_state(gst::State::Playing)
    {
        return Err(anyhow!(
            "Failed starting Pipeline {pipeline_id}. Reason: {error:#?}"
        ));
    }

    wait_for_element_state_async(
        gst::prelude::ObjectExt::downgrade(pipeline),
        gst::State::Playing,
        100,
        2,
    )
    .await
    .map_err(|error| {
        anyhow!("Failed setting Pipeline {pipeline_id} to Playing state. Reason: {error:?}")
    })
}

const RTP_CAPS_TIMEOUT: Duration = Duration::from_secs(10);
const RTP_CAPS_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Whether `caps` describe the H.264 / H.265 RTP video that WebRTC can carry.
fn is_video_rtp(caps: &gst::CapsRef) -> bool {
    caps.structure(0).is_some_and(|structure| {
        structure.name() == "application/x-rtp"
            && structure
                .get::<&str>("media")
                .is_ok_and(|media| media == "video")
            && matches!(
                structure.get::<&str>("encoding-name").unwrap_or(""),
                "H264" | "H265"
            )
    })
}

/// Poll the stored caps instead of probing the caps event: a sink pad runs its
/// probes before the tee forwards the event and stores the caps only after, so
/// a probe added while the event is inside the tee misses it for good.
async fn wait_for_rtp_caps(tee_sink: &gst::Pad) -> Result<()> {
    let deadline = tokio::time::Instant::now() + RTP_CAPS_TIMEOUT;
    while !tee_sink
        .current_caps()
        .is_some_and(|caps| is_video_rtp(&caps))
    {
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!("No RTP caps on the tee after {RTP_CAPS_TIMEOUT:?}"));
        }
        tokio::time::sleep(RTP_CAPS_POLL_INTERVAL).await;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sink pad runs its probes before its event function and stores the
    /// sticky caps only after it. A wait that starts while the caps event is
    /// still inside the tee sees neither the event nor `current_caps()`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wait_for_rtp_caps_sees_caps_that_are_still_inside_the_tee() {
        gst::init().unwrap();
        let pipeline = gst::parse::launch(concat!(
            "videotestsrc is-live=true ! video/x-raw,width=160,height=120,framerate=30/1",
            " ! x264enc tune=zerolatency speed-preset=ultrafast",
            " ! rtph264pay ! tee name=tee ! fakesink",
        ))
        .unwrap()
        .downcast::<gst::Pipeline>()
        .unwrap();
        let tee = pipeline.by_name("tee").unwrap();
        let tee_sink = tee.static_pad("sink").unwrap();

        // Hold the caps event inside the tee, after the sink pad probes ran.
        let (in_flight_tx, in_flight_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        tee.src_pads()[0].add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_pad, info| {
            if let Some(gst::PadProbeData::Event(ref event)) = info.data
                && matches!(event.view(), gst::EventView::Caps(_))
            {
                let _ = in_flight_tx.send(());
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
            gst::PadProbeReturn::Ok
        });

        pipeline.set_state(gst::State::Playing).unwrap();
        in_flight_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("caps event must reach the tee");
        assert!(
            tee_sink.current_caps().is_none(),
            "the caps must not be stored while the event is inside the tee"
        );

        let waiting_tee_sink = tee_sink.clone();
        let wait = tokio::spawn(async move { wait_for_rtp_caps(&waiting_tee_sink).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        release_tx.send(()).unwrap();

        let result = tokio::time::timeout(Duration::from_secs(2), wait).await;
        pipeline.set_state(gst::State::Null).unwrap();
        result
            .expect("wait_for_rtp_caps must see caps stored after the wait started")
            .unwrap()
            .unwrap();
    }
}
