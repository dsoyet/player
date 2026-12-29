// Adapted from Gallery (24e78ef7), src/play.cpp Reader and Audio.
// AVFrame and ALSA internals stay behind this narrow C ABI.
#include <alsa/asoundlib.h>
#include <fcntl.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/hwcontext_vaapi.h>
#include <libswresample/swresample.h>
#include <unistd.h>
#include <va/va_drmcommon.h>

#define CHECK(op) do { int err_ = (op); if (err_ < 0) return err_; } while (0)
#define RATE 48000

typedef struct {
    AVFormatContext *fmt;
    AVIOContext *io;
    AVCodecContext *codec;
    AVPacket *packet;
    AVFrame *frame;
    AVStream *stream;
    int64_t pts, duration;
} Reader;

typedef struct {
    Reader video, audio;
    snd_pcm_t *pcm;
    SwrContext *swr;
    int16_t *samples;
    int offset, count, eof, started;
    int64_t start, queued;
} Media;

static void close_reader(Reader *r) {
    av_frame_free(&r->frame);
    av_packet_free(&r->packet);
    avcodec_free_context(&r->codec);
    avformat_close_input(&r->fmt);
    avio_closep(&r->io);
}

void media_close(Media *m) {
    if (!m)
        return;
    if (m->pcm) {
        snd_pcm_drop(m->pcm);
        snd_pcm_close(m->pcm);
    }
    av_free(m->samples);
    swr_free(&m->swr);
    close_reader(&m->audio);
    close_reader(&m->video);
    av_free(m);
}

static int deny(AVFormatContext *s, AVIOContext **pb, const char *url,
                int flags, AVDictionary **opts) {
    (void)s; (void)pb; (void)url; (void)flags; (void)opts;
    return AVERROR(EACCES);
}

static enum AVPixelFormat gpu_format(AVCodecContext *s, const enum AVPixelFormat *p) {
    (void)s;
    for (; *p != AV_PIX_FMT_NONE; p++)
        if (*p == AV_PIX_FMT_VAAPI)
            return *p;
    return AV_PIX_FMT_NONE;
}

static int open_reader(Reader *r, const char *path, enum AVMediaType type) {
    AVFormatContext *fmt = r->fmt = avformat_alloc_context();
    r->packet = av_packet_alloc();
    r->frame = av_frame_alloc();
    if (!fmt || !r->packet || !r->frame)
        return AVERROR(ENOMEM);
    fmt->max_streams = 128;
    fmt->probesize = 4194304;
    fmt->max_analyze_duration = AV_TIME_BASE;
    // Use this local input only. Reject auxiliary URLs from the container.
    fmt->io_open = deny;
    CHECK(avio_open(&r->io, path, AVIO_FLAG_READ));
    fmt->pb = r->io;
    CHECK(avformat_open_input(&r->fmt, path, NULL, NULL));
    const AVCodec *decoder = NULL;
    int i = av_find_best_stream(fmt, type, -1, -1, &decoder, 0);
    CHECK(i);
    r->stream = fmt->streams[i];
    for (unsigned j = 0; j < fmt->nb_streams; j++)
        if (j != (unsigned)i)
            fmt->streams[j]->discard = AVDISCARD_ALL;
    AVCodecContext *ctx = r->codec = avcodec_alloc_context3(decoder);
    if (!ctx)
        return AVERROR(ENOMEM);
    CHECK(avcodec_parameters_to_context(ctx, r->stream->codecpar));
    ctx->pkt_timebase = r->stream->time_base;
    ctx->max_pixels = 8192LL * 4320;
    ctx->thread_count = 1;
    if (type == AVMEDIA_TYPE_VIDEO) {
        CHECK(av_hwdevice_ctx_create(&ctx->hw_device_ctx, AV_HWDEVICE_TYPE_VAAPI,
                                     "/dev/dri/renderD128", NULL, 0));
        ctx->get_format = gpu_format;
        ctx->extra_hw_frames = 2;
    }
    return avcodec_open2(ctx, decoder, NULL);
}

int media_open(Media **out, const char *path, int64_t *length) {
    if (geteuid() == 0)
        return AVERROR(EACCES);
    Media *m = *out = av_mallocz(sizeof(*m));
    if (!m)
        return AVERROR(ENOMEM);
    CHECK(open_reader(&m->video, path, AVMEDIA_TYPE_VIDEO));
    AVStream *stream = m->video.stream;
    *length = stream->duration > 0
        ? av_rescale_q(stream->duration, stream->time_base, AV_TIME_BASE_Q)
        : m->video.fmt->duration;
    fprintf(stderr, "Video codec=%s backend=VA-API\n", m->video.codec->codec->name);
    if (av_find_best_stream(m->video.fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0) >= 0) {
        int err = open_reader(&m->audio, path, AVMEDIA_TYPE_AUDIO);
        if (err == AVERROR_DECODER_NOT_FOUND) {
            fprintf(stderr, "Unsupported audio codec\n");
            return 0;
        }
        CHECK(err);
        CHECK(snd_pcm_open(&m->pcm, "default", SND_PCM_STREAM_PLAYBACK, SND_PCM_NONBLOCK));
        CHECK(snd_pcm_set_params(m->pcm, SND_PCM_FORMAT_S16_LE, SND_PCM_ACCESS_RW_INTERLEAVED,
                                 2, RATE, 0, 100000));
        fprintf(stderr, "Audio codec=%s backend=ALSA\n", m->audio.codec->codec->name);
    }
    return 0;
}

static int seek(Reader *r, int64_t us) {
    // Matroska often has cues for video only. Use that index for the
    // independent audio reader and trim by the actual decoded audio PTS.
    AVStream *index = r->stream;
    if (r->codec->codec_type == AVMEDIA_TYPE_AUDIO &&
        strstr(r->fmt->iformat->name, "matroska")) {
        int video = av_find_best_stream(r->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
        if (video >= 0)
            index = r->fmt->streams[video];
    }
    int64_t ts = av_rescale_q(us, AV_TIME_BASE_Q, index->time_base);
    ts = FFMAX(ts, index->start_time == AV_NOPTS_VALUE ? 0 : index->start_time);
    CHECK(av_seek_frame(r->fmt, index->index, ts, AVSEEK_FLAG_BACKWARD));
    avcodec_flush_buffers(r->codec);
    av_packet_unref(r->packet);
    av_frame_unref(r->frame);
    r->pts = us;
    r->duration = 0;
    return 0;
}

static int next(Reader *r) {
    AVFrame *f = r->frame;
    for (;;) {
        int status = avcodec_receive_frame(r->codec, f);
        if (status == 0) {
            AVRational tb = r->stream->time_base;
            r->pts = f->best_effort_timestamp != AV_NOPTS_VALUE
                ? av_rescale_q(f->best_effort_timestamp, tb, AV_TIME_BASE_Q)
                : av_sat_add64(r->pts, r->duration);
            if (f->duration > 0)
                r->duration = av_rescale_q(f->duration, tb, AV_TIME_BASE_Q);
            else if (f->nb_samples && f->sample_rate > 0)
                r->duration = av_rescale(f->nb_samples, AV_TIME_BASE, f->sample_rate);
            else
                r->duration = r->stream->avg_frame_rate.num > 0
                    ? av_rescale_q(1, av_inv_q(r->stream->avg_frame_rate), AV_TIME_BASE_Q)
                    : 33333;
            return 1;
        }
        if (status == AVERROR_EOF)
            return 0;
        if (status != AVERROR(EAGAIN))
            return status;
        do {
            av_packet_unref(r->packet);
            status = av_read_frame(r->fmt, r->packet);
        } while (status >= 0 && r->packet->stream_index != r->stream->index);
        if (status < 0 && status != AVERROR_EOF)
            return status;
        CHECK(avcodec_send_packet(r->codec, status < 0 ? NULL : r->packet));
    }
}

int video_next(Media *m, int jumping, int64_t *pts, int64_t *duration) {
    Reader *r = &m->video;
    if (jumping)
        CHECK(seek(r, *pts));
    for (;;) {
        int result = next(r);
        if (result <= 0)
            return result;
        if (r->frame->format != AV_PIX_FMT_VAAPI)
            return AVERROR(ENOSYS);
        if (!jumping || av_sat_add64(r->pts, r->duration) > *pts)
            break;
    }
    *pts = r->pts;
    *duration = r->duration;
    return 1;
}

typedef struct {
    AVFrame *held;
    uint64_t modifier[2];
    int fd[2];
    uint32_t pitch[2], offset[2], width, height;
    int ten, full;
    float kr, kb, aspect;
    VASurfaceID scratch;
} Picture;

static void destroy_scratch(VADisplay dpy, Picture *p) {
    if (p->scratch != VA_INVALID_SURFACE)
        vaDestroySurfaces(dpy, &p->scratch, 1);
}

void video_release(Picture *p) {
    AVHWFramesContext *frames = (void *)p->held->hw_frames_ctx->data;
    VADisplay dpy = ((AVVAAPIDeviceContext *)frames->device_ctx->hwctx)->display;
    for (int i = 0; i < 2; i++)
        if (p->fd[i] >= 0)
            close(p->fd[i]);
    destroy_scratch(dpy, p);
    av_frame_free(&p->held);
}

// If the decoder modifier cannot be imported as two Vulkan views, ask the
// media engine to copy to a linear surface. Never map or transfer pixels.
static VAStatus linear_copy(VADisplay dpy, AVFrame *f, VASurfaceID src, VASurfaceID *dst) {
    AVHWFramesContext *frames = (void *)f->hw_frames_ctx->data;
    int ten = frames->sw_format == AV_PIX_FMT_P010LE;
    uint64_t linear = 0;
    VADRMFormatModifierList list = {1, &linear};
    VASurfaceAttrib attrs[] = {
        { VASurfaceAttribPixelFormat, VA_SURFACE_ATTRIB_SETTABLE,
          { VAGenericValueTypeInteger, { .i = ten ? VA_FOURCC_P010 : VA_FOURCC_NV12 } } },
        { VASurfaceAttribDRMFormatModifiers, VA_SURFACE_ATTRIB_SETTABLE,
          { VAGenericValueTypePointer, { .p = &list } } },
        { VASurfaceAttribUsageHint, VA_SURFACE_ATTRIB_SETTABLE,
          { VAGenericValueTypeInteger, { .i = VA_SURFACE_ATTRIB_USAGE_HINT_EXPORT } } },
    };
    VAStatus err = vaCreateSurfaces(dpy, ten ? VA_RT_FORMAT_YUV420_10 : VA_RT_FORMAT_YUV420,
                                    frames->width, frames->height, dst, 1, attrs, 3);
    if (err)
        return err;
    VACopyObject from = { .obj_type = VACopyObjectSurface, .object.surface_id = src };
    VACopyObject to = { .obj_type = VACopyObjectSurface, .object.surface_id = *dst };
    return vaCopy(dpy, &to, &from, (VACopyOption){.bits.va_copy_sync = VA_EXEC_SYNC});
}

int video_export(Media *m, Picture *p, int linear) {
    AVFrame *f = m->video.frame;
    AVHWDeviceContext *device = (void *)m->video.codec->hw_device_ctx->data;
    VADisplay dpy = ((AVVAAPIDeviceContext *)device->hwctx)->display;
    VASurfaceID id = (uintptr_t)f->data[3];
    // PRIME does not itself guarantee decode completion for a Vulkan importer.
    p->scratch = VA_INVALID_SURFACE;
    VAStatus status = vaSyncSurface(dpy, id);
    if (!status && linear) {
        status = linear_copy(dpy, f, id, &p->scratch);
        id = p->scratch;
    }
    VADRMPRIMESurfaceDescriptor desc = {0};
    if (!status)
        status = vaExportSurfaceHandle(dpy, id, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                                       VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS,
                                       &desc);
    if (status) {
        destroy_scratch(dpy, p);
        fprintf(stderr, "VA surface export: %s\n", vaErrorStr(status));
        return AVERROR_EXTERNAL;
    }
    int err = AVERROR_INVALIDDATA;
    p->fd[0] = p->fd[1] = -1;
    p->ten = desc.fourcc == VA_FOURCC_P010;
    p->width = f->width;
    p->height = f->height;
    if ((!p->ten && desc.fourcc != VA_FOURCC_NV12) ||
        desc.num_layers != 1 || desc.layers[0].drm_format != desc.fourcc ||
        desc.layers[0].num_planes != 2 || desc.width < p->width || desc.height < p->height)
        goto done;
    for (int i = 0; i < 2; i++) {
        unsigned obj = desc.layers[0].object_index[i];
        if (obj >= desc.num_objects)
            goto done;
        p->modifier[i] = desc.objects[obj].drm_format_modifier;
        p->pitch[i] = desc.layers[0].pitch[i];
        p->offset[i] = desc.layers[0].offset[i];
        if (p->modifier[i] == 0x00ffffffffffffffULL ||
            p->pitch[i] < p->width * (p->ten + 1) || p->offset[i] >= desc.objects[obj].size)
            goto done;
        p->fd[i] = fcntl(desc.objects[obj].fd, F_DUPFD_CLOEXEC, 0);
        if (p->fd[i] < 0) {
            err = AVERROR(errno);
            goto done;
        }
    }
    p->held = av_frame_clone(f);
    if (!p->held) {
        err = AVERROR(ENOMEM);
        goto done;
    }
    p->full = f->color_range == AVCOL_RANGE_JPEG;
    int hd = f->colorspace == AVCOL_SPC_BT709 ||
             (f->colorspace == AVCOL_SPC_UNSPECIFIED && f->height > 576);
    int wide = f->colorspace == AVCOL_SPC_BT2020_NCL;
    p->kr = wide ? .2627f : hd ? .2126f : .299f;
    p->kb = wide ? .0593f : hd ? .0722f : .114f;
    AVRational sar = av_guess_sample_aspect_ratio(m->video.fmt, m->video.stream, f);
    p->aspect = (float)f->width / f->height * (sar.num > 0 ? av_q2d(sar) : 1.);
    err = 0;
done:
    for (unsigned i = 0; i < desc.num_objects; i++)
        close(desc.objects[i].fd);
    if (err) {
        destroy_scratch(dpy, p);
        fprintf(stderr, "Invalid VA layout: fourcc=%08x, layers=%u, planes=%u\n",
                desc.fourcc, desc.num_layers, desc.layers[0].num_planes);
        for (int i = 0; i < 2; i++)
            if (p->fd[i] >= 0)
                close(p->fd[i]);
    }
    return err;
}

int audio_reset(Media *m, int64_t start, int play) {
    if (!m->pcm)
        return 0;
    if (snd_pcm_state(m->pcm) != SND_PCM_STATE_SETUP)
        CHECK(snd_pcm_drop(m->pcm));
    if (!play)
        return 0;
    CHECK(snd_pcm_prepare(m->pcm));
    // Start slightly earlier to prime the resampler and overlapping codecs.
    if (m->started)
        CHECK(seek(&m->audio, av_sat_sub64(start, 100000)));
    m->started = 1;
    swr_free(&m->swr);
    m->start = start;
    m->queued = m->offset = m->count = m->eof = 0;
    return 0;
}

static int audio_block(Media *m, int level) {
    Reader *r = &m->audio;
    AVFrame *f = r->frame;
    int result = next(r);
    if (result <= 0)
        return result;
    if (!m->swr) {
        AVChannelLayout stereo = AV_CHANNEL_LAYOUT_STEREO;
        CHECK(swr_alloc_set_opts2(&m->swr, &stereo, AV_SAMPLE_FMT_S16, RATE, &f->ch_layout,
                                  f->format, f->sample_rate, 0, NULL));
        CHECK(swr_init(m->swr));
    }
    int64_t delta = av_sat_sub64(av_rescale(av_sat_sub64(r->pts, m->start), RATE, AV_TIME_BASE),
                                 m->queued);
    if (delta == INT64_MIN)
        return AVERROR_INVALIDDATA;
    if (m->queued && llabs(delta) < 96)
        delta = 0;
    int pad = av_clip64(delta, 0, 10 * RATE);
    int cap = swr_get_out_samples(m->swr, f->nb_samples);
    if (cap <= 0 || cap > 10 * RATE)
        return AVERROR_INVALIDDATA;
    CHECK(av_reallocp(&m->samples, (pad + cap) * 4));
    memset(m->samples, 0, pad * 4);
    uint8_t *dst = (uint8_t *)(m->samples + pad * 2);
    int n = swr_convert(m->swr, &dst, cap, (const uint8_t **)f->extended_data, f->nb_samples);
    CHECK(n);
    m->offset = av_clip64(-delta, 0, n);
    m->count = n + pad;
    for (int i = m->offset * 2; i < m->count * 2; i++)
        m->samples[i] = m->samples[i] * level / 100;
    return 1;
}

// Bounded, nonblocking refill. Hardware delay excludes still queued samples
// from the clock, including at startup and following underruns.
int audio_tick(Media *m, int level, int64_t *position) {
    if (!m->pcm)
        return 0;
    while (!m->eof) {
        if (m->offset == m->count) {
            int result = audio_block(m, level);
            CHECK(result);
            if (!result) {
                m->eof = 1;
                break;
            }
            if (m->offset == m->count)
                continue;
        }
        snd_pcm_sframes_t n = snd_pcm_writei(m->pcm, m->samples + 2 * m->offset,
                                              m->count - m->offset);
        if (n == -EAGAIN || !n)
            break;
        if (n < 0) {
            CHECK(snd_pcm_recover(m->pcm, n, 1));
            continue;
        }
        m->offset += n;
        m->queued += n;
    }
    if (m->queued && snd_pcm_state(m->pcm) == SND_PCM_STATE_PREPARED)
        CHECK(snd_pcm_start(m->pcm));
    snd_pcm_sframes_t delay;
    int err = snd_pcm_delay(m->pcm, &delay);
    if (m->eof && (err == -EPIPE || (!err && delay <= 0)))
        return 0;
    CHECK(err);
    *position = av_sat_add64(m->start, av_rescale(FFMAX(0, m->queued - delay), AV_TIME_BASE, RATE));
    return 1;
}
