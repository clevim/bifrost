/* Produtor de vídeo para os testes da tela (tests/tela_pipewire.rs).
 *
 * Imita o KWin 6.8.4 (src/plugins/screencast/screencaststream.cpp): os mesmos
 * EnumFormat de memória comum (buildFormats sem DMA-BUF: BGRA/BGRx, tamanho fixo,
 * framerate 0/1, maxFramerate até 60) e os mesmos params de Buffers e Meta de
 * newStreamParams() no caminho MemFd: buffers=Range(3, 2, 4), blocks=1, size, stride,
 * align=16, dataType=MemFd; metas Cursor, VideoDamage e Header. É o "buffers até 4"
 * que o pipewiresrc 1.0.5 (min-buffers 8) não aceita num PipeWire >= 1.5.81.
 *
 * Com --antigo usa buffers Range(16, 2, 16), como o KWin antigo.
 * Escreve o id do nó na saída padrão quando o stream fica pronto. */
#define _GNU_SOURCE
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <unistd.h>
#include <time.h>
#include <sys/mman.h>
#include <spa/param/video/format-utils.h>
#include <spa/param/buffers.h>
#include <spa/pod/builder.h>
#include <spa/buffer/meta.h>
#include <pipewire/pipewire.h>

#define W 1920
#define H 1080
static int antigo = 0;
struct dados { struct pw_main_loop *loop; struct pw_stream *stream; struct spa_source *timer;
  struct spa_video_info_raw fmt; int quadro; };

static struct spa_pod *formato(struct spa_pod_builder *b) {
  struct spa_rectangle s = SPA_RECTANGLE(W, H);
  struct spa_fraction f0 = SPA_FRACTION(0, 1), fmax = SPA_FRACTION(60, 1);
  struct spa_pod_frame f;
  spa_pod_builder_push_object(b, &f, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
  spa_pod_builder_add(b, SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video), 0);
  spa_pod_builder_add(b, SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw), 0);
  spa_pod_builder_add(b, SPA_FORMAT_VIDEO_size, SPA_POD_CHOICE_RANGE_Rectangle(&s, &s, &s), 0);
  spa_pod_builder_add(b, SPA_FORMAT_VIDEO_framerate, SPA_POD_Fraction(&f0), 0);
  spa_pod_builder_add(b, SPA_FORMAT_VIDEO_maxFramerate,
      SPA_POD_CHOICE_RANGE_Fraction(&fmax, &f0, &fmax), 0);
  spa_pod_builder_add(b, SPA_FORMAT_VIDEO_format,
      SPA_POD_CHOICE_ENUM_Id(3, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRx), 0);
  return spa_pod_builder_pop(b, &f);
}

static void on_param_changed(void *data, uint32_t id, const struct spa_pod *param) {
  struct dados *d = data;
  if (!param || id != SPA_PARAM_Format) return;
  spa_format_video_raw_parse(param, &d->fmt);
  fprintf(stderr, "kwin_falso: formato %ux%u fmt=%d\n", d->fmt.size.width, d->fmt.size.height, d->fmt.format);
  int stride = SPA_ROUND_UP_N(W * 4, 4);
  uint8_t buf[1024];
  struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof(buf));
  const struct spa_pod *params[4];
  int bmin = 2, bdef = antigo ? 16 : 3, bmax = antigo ? 16 : 4;
  params[0] = spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
      SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(bdef, bmin, bmax),
      SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int(1 << SPA_DATA_MemFd),
      SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
      SPA_PARAM_BUFFERS_size, SPA_POD_Int(stride * H),
      SPA_PARAM_BUFFERS_stride, SPA_POD_Int(stride),
      SPA_PARAM_BUFFERS_align, SPA_POD_Int(16));
  params[1] = spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
      SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Cursor),
      SPA_PARAM_META_size, SPA_POD_Int(sizeof(struct spa_meta_cursor) + sizeof(struct spa_meta_bitmap) + 64 * 64 * 4));
  params[2] = spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
      SPA_PARAM_META_type, SPA_POD_Id(SPA_META_VideoDamage),
      SPA_PARAM_META_size, SPA_POD_CHOICE_RANGE_Int(sizeof(struct spa_meta_region) * 16,
          sizeof(struct spa_meta_region), sizeof(struct spa_meta_region) * 16));
  params[3] = spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
      SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Header),
      SPA_PARAM_META_size, SPA_POD_Int(sizeof(struct spa_meta_header)));
  pw_stream_update_params(d->stream, params, 4);
}

static void on_add_buffer(void *data, struct pw_buffer *pb) {
  struct spa_data *sd = &pb->buffer->datas[0];
  if (!(sd->type & (1 << SPA_DATA_MemFd))) { fprintf(stderr, "kwin_falso: sem memfd\n"); return; }
  int fd = memfd_create("kwin-falso", MFD_CLOEXEC | MFD_ALLOW_SEALING);
  size_t tam = (size_t)W * 4 * H;
  if (fd < 0 || ftruncate(fd, tam) < 0) return;
  sd->type = SPA_DATA_MemFd; sd->flags = SPA_DATA_FLAG_READWRITE; sd->fd = fd;
  sd->mapoffset = 0; sd->maxsize = tam;
  sd->data = mmap(NULL, tam, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  fprintf(stderr, "kwin_falso: buffer memfd %zu bytes\n", tam);
}
static void on_remove_buffer(void *data, struct pw_buffer *pb) {
  struct spa_data *sd = &pb->buffer->datas[0];
  if (sd->data) munmap(sd->data, sd->maxsize);
  if (sd->fd >= 0) close(sd->fd);
}
static void on_state(void *data, enum pw_stream_state old, enum pw_stream_state st, const char *err) {
  struct dados *d = data;
  fprintf(stderr, "kwin_falso: estado %s%s%s\n", pw_stream_state_as_string(st), err ? ": " : "", err ? err : "");
  if (st == PW_STREAM_STATE_PAUSED) {
    printf("%u\n", pw_stream_get_node_id(d->stream)); fflush(stdout);
  }
  if (st == PW_STREAM_STATE_STREAMING) {
    struct timespec t = { 0, 1 }, i = { 0, 33333333 };
    pw_loop_update_timer(pw_main_loop_get_loop(d->loop), d->timer, &t, &i, false);
  }
}
static void on_timer(void *data, uint64_t exp) {
  struct dados *d = data;
  struct pw_buffer *pb = pw_stream_dequeue_buffer(d->stream);
  if (!pb) return;
  struct spa_data *sd = &pb->buffer->datas[0];
  /* Como o KWin (addHeader): pts em CLOCK_MONOTONIC e número de sequência. */
  struct spa_meta_header *h = spa_buffer_find_meta_data(pb->buffer, SPA_META_Header, sizeof(*h));
  if (h) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    h->flags = 0; h->dts_offset = 0; h->seq = d->quadro;
    h->pts = (int64_t)ts.tv_sec * SPA_NSEC_PER_SEC + ts.tv_nsec;
  }
  if (sd->data) memset(sd->data, d->quadro & 0xff, sd->maxsize);
  d->quadro++;
  sd->chunk->offset = 0; sd->chunk->stride = W * 4; sd->chunk->size = W * 4 * H;
  pw_stream_queue_buffer(d->stream, pb);
}
static const struct pw_stream_events ev = { PW_VERSION_STREAM_EVENTS,
  .state_changed = on_state, .param_changed = on_param_changed,
  .add_buffer = on_add_buffer, .remove_buffer = on_remove_buffer };

int main(int argc, char **argv) {
  struct dados d = { 0 };
  antigo = argc > 1 && !strcmp(argv[1], "--antigo");
  pw_init(&argc, &argv);
  d.loop = pw_main_loop_new(NULL);
  d.timer = pw_loop_add_timer(pw_main_loop_get_loop(d.loop), on_timer, &d);
  d.stream = pw_stream_new_simple(pw_main_loop_get_loop(d.loop), "kwin-falso",
      pw_properties_new(PW_KEY_MEDIA_CLASS, "Video/Source", PW_KEY_MEDIA_TYPE, "Video", NULL), &ev, &d);
  uint8_t buf[1024];
  struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof(buf));
  const struct spa_pod *params[1] = { formato(&b) };
  pw_stream_connect(d.stream, PW_DIRECTION_OUTPUT, PW_ID_ANY,
      PW_STREAM_FLAG_DRIVER | PW_STREAM_FLAG_ALLOC_BUFFERS, params, 1);
  pw_main_loop_run(d.loop);
  return 0;
}
