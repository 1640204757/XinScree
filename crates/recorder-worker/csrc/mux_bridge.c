#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/avutil.h>
#include <libavutil/dict.h>
#include <libavutil/mathematics.h>

#ifdef _WIN32
#include <windows.h>
#endif

typedef struct XsMuxer {
    AVFormatContext* fmt_ctx;
    AVStream* video_stream;
    AVStream* audio_streams[2];
    int audio_count;
    int header_written;
    int64_t bytes_written;
} XsMuxer;

typedef struct XsProbeInfo {
    int32_t video_streams;
    int32_t audio_streams;
    int32_t width;
    int32_t height;
    int64_t duration_us;
    int64_t total_packets;
} XsProbeInfo;

static void set_err(char* err_buf, size_t err_cap, const char* msg, int av_err) {
    if (!err_buf || err_cap == 0) {
        return;
    }
    if (av_err < 0) {
        char av_msg[128] = {0};
        av_strerror(av_err, av_msg, sizeof(av_msg));
        snprintf(err_buf, err_cap, "%s: %s (%d)", msg, av_msg, av_err);
    } else {
        snprintf(err_buf, err_cap, "%s", msg);
    }
}

static enum AVCodecID map_video_codec(int32_t codec_id) {
    return codec_id == 1 ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264;
}

int32_t xs_mux_open(
    const char* path_utf8,
    int32_t video_codec,
    int32_t width,
    int32_t height,
    int32_t fps_num,
    int32_t fps_den,
    const uint8_t* video_extradata,
    size_t video_extradata_len,
    int32_t audio_count,
    int32_t sample_rate,
    int32_t audio_bitrate_bps,
    const uint8_t* audio_extradata,
    size_t audio_extradata_len,
    XsMuxer** out_muxer,
    char* err_buf,
    size_t err_cap
) {
    if (!path_utf8 || !out_muxer || width <= 0 || height <= 0 || audio_count < 0 || audio_count > 2) {
        set_err(err_buf, err_cap, "invalid arguments to xs_mux_open", 0);
        return -1;
    }
    *out_muxer = NULL;

    XsMuxer* m = (XsMuxer*)calloc(1, sizeof(XsMuxer));
    if (!m) {
        set_err(err_buf, err_cap, "out of memory allocating XsMuxer", 0);
        return -1;
    }
    m->audio_count = audio_count;

    int rc = avformat_alloc_output_context2(&m->fmt_ctx, NULL, "matroska", path_utf8);
    if (rc < 0 || !m->fmt_ctx) {
        set_err(err_buf, err_cap, "avformat_alloc_output_context2 failed", rc);
        free(m);
        return -1;
    }

    AVStream* vst = avformat_new_stream(m->fmt_ctx, NULL);
    if (!vst) {
        set_err(err_buf, err_cap, "failed to create video stream", 0);
        avformat_free_context(m->fmt_ctx);
        free(m);
        return -1;
    }
    vst->id = 0;
    vst->time_base = (AVRational){1, 10000000};
    vst->avg_frame_rate = (AVRational){fps_num > 0 ? fps_num : 60, fps_den > 0 ? fps_den : 1};
    vst->r_frame_rate = vst->avg_frame_rate;
    vst->codecpar->codec_type = AVMEDIA_TYPE_VIDEO;
    vst->codecpar->codec_id = map_video_codec(video_codec);
    vst->codecpar->width = width;
    vst->codecpar->height = height;
    vst->codecpar->format = AV_PIX_FMT_NV12;
    vst->codecpar->color_range = AVCOL_RANGE_MPEG;
    vst->codecpar->color_primaries = AVCOL_PRI_BT709;
    vst->codecpar->color_trc = AVCOL_TRC_BT709;
    vst->codecpar->color_space = AVCOL_SPC_BT709;

    if (video_extradata && video_extradata_len > 0) {
        vst->codecpar->extradata = (uint8_t*)av_mallocz(video_extradata_len + AV_INPUT_BUFFER_PADDING_SIZE);
        if (!vst->codecpar->extradata) {
            set_err(err_buf, err_cap, "out of memory for video extradata", 0);
            avformat_free_context(m->fmt_ctx);
            free(m);
            return -1;
        }
        memcpy(vst->codecpar->extradata, video_extradata, video_extradata_len);
        vst->codecpar->extradata_size = (int)video_extradata_len;
    }
    m->video_stream = vst;

    for (int i = 0; i < audio_count; i++) {
        AVStream* ast = avformat_new_stream(m->fmt_ctx, NULL);
        if (!ast) {
            set_err(err_buf, err_cap, "failed to create audio stream", 0);
            avformat_free_context(m->fmt_ctx);
            free(m);
            return -1;
        }
        ast->id = 1 + i;
        ast->time_base = (AVRational){1, 10000000};
        ast->codecpar->codec_type = AVMEDIA_TYPE_AUDIO;
        ast->codecpar->codec_id = AV_CODEC_ID_AAC;
        ast->codecpar->sample_rate = sample_rate > 0 ? sample_rate : 48000;
        ast->codecpar->bit_rate = audio_bitrate_bps > 0 ? audio_bitrate_bps : 192000;
        av_channel_layout_default(&ast->codecpar->ch_layout, 2);

        if (audio_extradata && audio_extradata_len > 0) {
            ast->codecpar->extradata = (uint8_t*)av_mallocz(audio_extradata_len + AV_INPUT_BUFFER_PADDING_SIZE);
            if (!ast->codecpar->extradata) {
                set_err(err_buf, err_cap, "out of memory for audio extradata", 0);
                avformat_free_context(m->fmt_ctx);
                free(m);
                return -1;
            }
            memcpy(ast->codecpar->extradata, audio_extradata, audio_extradata_len);
            ast->codecpar->extradata_size = (int)audio_extradata_len;
        }
        av_dict_set(&ast->metadata, "title", i == 0 ? "System Audio" : "Microphone", 0);
        m->audio_streams[i] = ast;
    }

    if (!(m->fmt_ctx->oformat->flags & AVFMT_NOFILE)) {
        rc = avio_open(&m->fmt_ctx->pb, path_utf8, AVIO_FLAG_WRITE);
        if (rc < 0) {
            set_err(err_buf, err_cap, "avio_open failed", rc);
            avformat_free_context(m->fmt_ctx);
            free(m);
            return -1;
        }
    }

    AVDictionary* opts = NULL;
    av_dict_set(&opts, "live", "1", 0);
    rc = avformat_write_header(m->fmt_ctx, &opts);
    av_dict_free(&opts);
    if (rc < 0) {
        set_err(err_buf, err_cap, "avformat_write_header failed", rc);
        avio_closep(&m->fmt_ctx->pb);
        avformat_free_context(m->fmt_ctx);
        free(m);
        return -1;
    }
    m->header_written = 1;
    *out_muxer = m;
    return 0;
}

int32_t xs_mux_write_video(
    XsMuxer* m,
    const uint8_t* data,
    size_t len,
    int64_t pts_100ns,
    int64_t dts_100ns,
    int64_t duration_100ns,
    int32_t is_keyframe,
    char* err_buf,
    size_t err_cap
) {
    if (!m || !m->fmt_ctx || !m->video_stream || !data || len == 0) {
        set_err(err_buf, err_cap, "invalid arguments to xs_mux_write_video", 0);
        return -1;
    }
    AVPacket* pkt = av_packet_alloc();
    if (!pkt) {
        set_err(err_buf, err_cap, "av_packet_alloc failed", 0);
        return -1;
    }
    int rc = av_new_packet(pkt, (int)len);
    if (rc < 0) {
        av_packet_free(&pkt);
        set_err(err_buf, err_cap, "av_new_packet failed", rc);
        return -1;
    }
    memcpy(pkt->data, data, len);
    pkt->stream_index = m->video_stream->index;
    pkt->pts = av_rescale_q(pts_100ns, (AVRational){1, 10000000}, m->video_stream->time_base);
    pkt->dts = av_rescale_q(dts_100ns, (AVRational){1, 10000000}, m->video_stream->time_base);
    if (duration_100ns > 0) {
        pkt->duration = av_rescale_q(duration_100ns, (AVRational){1, 10000000}, m->video_stream->time_base);
    }
    if (is_keyframe) {
        pkt->flags |= AV_PKT_FLAG_KEY;
    }

    rc = av_interleaved_write_frame(m->fmt_ctx, pkt);
    av_packet_free(&pkt);
    if (rc < 0) {
        set_err(err_buf, err_cap, "av_interleaved_write_frame (video) failed", rc);
        return -1;
    }
    m->bytes_written += (int64_t)len;
    return 0;
}

int32_t xs_mux_write_audio(
    XsMuxer* m,
    int32_t track_idx,
    const uint8_t* data,
    size_t len,
    int64_t pts_100ns,
    int64_t duration_100ns,
    char* err_buf,
    size_t err_cap
) {
    if (!m || !m->fmt_ctx || track_idx < 0 || track_idx >= m->audio_count || !data || len == 0) {
        set_err(err_buf, err_cap, "invalid arguments to xs_mux_write_audio", 0);
        return -1;
    }
    AVStream* ast = m->audio_streams[track_idx];
    AVPacket* pkt = av_packet_alloc();
    if (!pkt) {
        set_err(err_buf, err_cap, "av_packet_alloc failed", 0);
        return -1;
    }
    int rc = av_new_packet(pkt, (int)len);
    if (rc < 0) {
        av_packet_free(&pkt);
        set_err(err_buf, err_cap, "av_new_packet failed", rc);
        return -1;
    }
    memcpy(pkt->data, data, len);
    pkt->stream_index = ast->index;
    pkt->pts = av_rescale_q(pts_100ns, (AVRational){1, 10000000}, ast->time_base);
    pkt->dts = pkt->pts;
    if (duration_100ns > 0) {
        pkt->duration = av_rescale_q(duration_100ns, (AVRational){1, 10000000}, ast->time_base);
    }

    rc = av_interleaved_write_frame(m->fmt_ctx, pkt);
    av_packet_free(&pkt);
    if (rc < 0) {
        set_err(err_buf, err_cap, "av_interleaved_write_frame (audio) failed", rc);
        return -1;
    }
    m->bytes_written += (int64_t)len;
    return 0;
}

int32_t xs_mux_flush(XsMuxer* m, int64_t* out_file_pos, char* err_buf, size_t err_cap) {
    if (!m || !m->fmt_ctx) {
        set_err(err_buf, err_cap, "invalid muxer in xs_mux_flush", 0);
        return -1;
    }
    int rc = av_interleaved_write_frame(m->fmt_ctx, NULL);
    if (rc < 0) {
        set_err(err_buf, err_cap, "av_interleaved_write_frame(NULL) flush failed", rc);
        return -1;
    }
    if (m->fmt_ctx->pb) {
        avio_flush(m->fmt_ctx->pb);
        if (m->fmt_ctx->pb->error < 0) {
            set_err(err_buf, err_cap, "avio_flush error", m->fmt_ctx->pb->error);
            return -1;
        }
        if (out_file_pos) {
            *out_file_pos = avio_tell(m->fmt_ctx->pb);
        }
    }
    return 0;
}

int32_t xs_mux_close(XsMuxer* m, char* err_buf, size_t err_cap) {
    if (!m) {
        return 0;
    }
    int final_rc = 0;
    if (m->fmt_ctx) {
        if (m->header_written) {
            int rc = av_write_trailer(m->fmt_ctx);
            if (rc < 0) {
                set_err(err_buf, err_cap, "av_write_trailer failed", rc);
                final_rc = -1;
            }
        }
        if (m->fmt_ctx->pb) {
            avio_flush(m->fmt_ctx->pb);
            int rc = avio_closep(&m->fmt_ctx->pb);
            if (rc < 0 && final_rc == 0) {
                set_err(err_buf, err_cap, "avio_closep failed", rc);
                final_rc = -1;
            }
        }
        avformat_free_context(m->fmt_ctx);
    }
    free(m);
    return final_rc;
}

int32_t xs_remux_mkv_to_mp4(
    const char* src_mkv_utf8,
    const char* dst_mp4_utf8,
    char* err_buf,
    size_t err_cap
) {
    if (!src_mkv_utf8 || !dst_mp4_utf8) {
        set_err(err_buf, err_cap, "invalid arguments to xs_remux_mkv_to_mp4", 0);
        return -1;
    }

    AVFormatContext* in_ctx = NULL;
    AVFormatContext* out_ctx = NULL;
    int* stream_mapping = NULL;
    int32_t result = -1;

    int rc = avformat_open_input(&in_ctx, src_mkv_utf8, NULL, NULL);
    if (rc < 0) {
        set_err(err_buf, err_cap, "avformat_open_input failed", rc);
        goto cleanup;
    }

    rc = avformat_find_stream_info(in_ctx, NULL);
    if (rc < 0) {
        set_err(err_buf, err_cap, "avformat_find_stream_info failed", rc);
        goto cleanup;
    }

    rc = avformat_alloc_output_context2(&out_ctx, NULL, "mp4", dst_mp4_utf8);
    if (rc < 0 || !out_ctx) {
        set_err(err_buf, err_cap, "avformat_alloc_output_context2(mp4) failed", rc);
        goto cleanup;
    }

    stream_mapping = (int*)calloc(in_ctx->nb_streams, sizeof(int));
    if (!stream_mapping) {
        set_err(err_buf, err_cap, "out of memory for stream mapping", 0);
        goto cleanup;
    }

    int out_idx = 0;
    for (unsigned int i = 0; i < in_ctx->nb_streams; i++) {
        AVStream* in_st = in_ctx->streams[i];
        enum AVMediaType mtype = in_st->codecpar->codec_type;
        if (mtype != AVMEDIA_TYPE_VIDEO && mtype != AVMEDIA_TYPE_AUDIO) {
            stream_mapping[i] = -1;
            continue;
        }
        AVStream* out_st = avformat_new_stream(out_ctx, NULL);
        if (!out_st) {
            set_err(err_buf, err_cap, "failed creating mp4 output stream", 0);
            goto cleanup;
        }
        rc = avcodec_parameters_copy(out_st->codecpar, in_st->codecpar);
        if (rc < 0) {
            set_err(err_buf, err_cap, "avcodec_parameters_copy failed", rc);
            goto cleanup;
        }
        out_st->codecpar->codec_tag = 0;
        out_st->time_base = in_st->time_base;
        av_dict_copy(&out_st->metadata, in_st->metadata, 0);
        stream_mapping[i] = out_idx++;
    }

    if (out_idx == 0) {
        set_err(err_buf, err_cap, "no video or audio streams found to remux", 0);
        goto cleanup;
    }

    if (!(out_ctx->oformat->flags & AVFMT_NOFILE)) {
        rc = avio_open(&out_ctx->pb, dst_mp4_utf8, AVIO_FLAG_WRITE);
        if (rc < 0) {
            set_err(err_buf, err_cap, "avio_open(mp4) failed", rc);
            goto cleanup;
        }
    }

    AVDictionary* opts = NULL;
    av_dict_set(&opts, "movflags", "+faststart", 0);
    rc = avformat_write_header(out_ctx, &opts);
    av_dict_free(&opts);
    if (rc < 0) {
        set_err(err_buf, err_cap, "avformat_write_header(mp4) failed", rc);
        goto cleanup;
    }

    AVPacket* pkt = av_packet_alloc();
    if (!pkt) {
        set_err(err_buf, err_cap, "av_packet_alloc failed", 0);
        goto cleanup;
    }

    int64_t last_dts[8];
    for (int k = 0; k < 8; k++) {
        last_dts[k] = AV_NOPTS_VALUE;
    }

    while (1) {
        rc = av_read_frame(in_ctx, pkt);
        if (rc == AVERROR_EOF) {
            break;
        }
        if (rc < 0) {
            // Truncated MKV tail after a crash: stop cleanly at the last valid cluster packet.
            break;
        }
        int mapped = (pkt->stream_index < (int)in_ctx->nb_streams) ? stream_mapping[pkt->stream_index] : -1;
        if (mapped < 0) {
            av_packet_unref(pkt);
            continue;
        }

        AVStream* in_st = in_ctx->streams[pkt->stream_index];
        AVStream* out_st = out_ctx->streams[mapped];
        pkt->stream_index = mapped;

        if (pkt->pts == AV_NOPTS_VALUE && pkt->dts != AV_NOPTS_VALUE) {
            pkt->pts = pkt->dts;
        }
        if (pkt->dts == AV_NOPTS_VALUE && pkt->pts != AV_NOPTS_VALUE) {
            pkt->dts = pkt->pts;
        }
        av_packet_rescale_ts(pkt, in_st->time_base, out_st->time_base);
        if (mapped < 8 && pkt->dts != AV_NOPTS_VALUE) {
            if (last_dts[mapped] != AV_NOPTS_VALUE && pkt->dts <= last_dts[mapped]) {
                pkt->dts = last_dts[mapped] + 1;
                if (pkt->pts < pkt->dts) {
                    pkt->pts = pkt->dts;
                }
            }
            last_dts[mapped] = pkt->dts;
        }
        pkt->pos = -1;

        rc = av_interleaved_write_frame(out_ctx, pkt);
        av_packet_unref(pkt);
        if (rc < 0) {
            av_packet_free(&pkt);
            set_err(err_buf, err_cap, "av_interleaved_write_frame(mp4) failed", rc);
            goto cleanup;
        }
    }
    av_packet_free(&pkt);

    rc = av_write_trailer(out_ctx);
    if (rc < 0) {
        set_err(err_buf, err_cap, "av_write_trailer(mp4) failed", rc);
        goto cleanup;
    }

    result = 0;

cleanup:
    if (stream_mapping) {
        free(stream_mapping);
    }
    if (out_ctx) {
        if (out_ctx->pb) {
            avio_closep(&out_ctx->pb);
        }
        avformat_free_context(out_ctx);
    }
    if (in_ctx) {
        avformat_close_input(&in_ctx);
    }
    return result;
}

int32_t xs_probe_media(
    const char* path_utf8,
    XsProbeInfo* out_info,
    char* err_buf,
    size_t err_cap
) {
    if (!path_utf8 || !out_info) {
        set_err(err_buf, err_cap, "invalid arguments to xs_probe_media", 0);
        return -1;
    }
    memset(out_info, 0, sizeof(*out_info));

    AVFormatContext* ctx = NULL;
    int rc = avformat_open_input(&ctx, path_utf8, NULL, NULL);
    if (rc < 0) {
        set_err(err_buf, err_cap, "avformat_open_input failed", rc);
        return -1;
    }
    rc = avformat_find_stream_info(ctx, NULL);
    if (rc < 0) {
        set_err(err_buf, err_cap, "avformat_find_stream_info failed", rc);
        avformat_close_input(&ctx);
        return -1;
    }

    for (unsigned int i = 0; i < ctx->nb_streams; i++) {
        AVStream* st = ctx->streams[i];
        if (st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
            out_info->video_streams++;
            if (out_info->width == 0) {
                out_info->width = st->codecpar->width;
                out_info->height = st->codecpar->height;
            }
        } else if (st->codecpar->codec_type == AVMEDIA_TYPE_AUDIO) {
            out_info->audio_streams++;
        }
    }
    out_info->duration_us = (ctx->duration > 0) ? ctx->duration : 0;

    int64_t first_pts_us = INT64_MAX;
    int64_t last_end_us = INT64_MIN;
    AVPacket* pkt = av_packet_alloc();
    if (!pkt) {
        set_err(err_buf, err_cap, "av_packet_alloc failed", AVERROR(ENOMEM));
        avformat_close_input(&ctx);
        return -1;
    }
    while (av_read_frame(ctx, pkt) >= 0) {
        out_info->total_packets++;
        // A truncated MKV may have no Duration element. Derive the readable duration from packets.
        const int64_t ts = pkt->pts != AV_NOPTS_VALUE ? pkt->pts : pkt->dts;
        if (out_info->duration_us == 0 && ts != AV_NOPTS_VALUE) {
            const AVRational tb = ctx->streams[pkt->stream_index]->time_base;
            const int64_t start_us = av_rescale_q(ts, tb, AV_TIME_BASE_Q);
            const int64_t duration_us = pkt->duration > 0 ? av_rescale_q(pkt->duration, tb, AV_TIME_BASE_Q) : 0;
            if (start_us < first_pts_us) first_pts_us = start_us;
            if (start_us <= INT64_MAX - duration_us && start_us + duration_us > last_end_us) {
                last_end_us = start_us + duration_us;
            }
        }
        av_packet_unref(pkt);
    }
    av_packet_free(&pkt);
    if (out_info->duration_us == 0 && last_end_us > first_pts_us
        && (first_pts_us >= 0 || last_end_us <= INT64_MAX + first_pts_us)) {
        out_info->duration_us = last_end_us - first_pts_us;
    }

    avformat_close_input(&ctx);
    return 0;
}
