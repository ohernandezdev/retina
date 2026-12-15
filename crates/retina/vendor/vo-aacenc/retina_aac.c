/* Retina's interface to vo-aacenc: open an AAC-LC encoder, encode 1024-sample frames of
 * interleaved 16-bit PCM, close. Part of Retina (MIT). */
#include <stdlib.h>
#include <string.h>
#include "voAAC.h"
#include "cmnMemory.h"

typedef struct {
    VO_AUDIO_CODECAPI api;
    VO_HANDLE handle;
    VO_MEM_OPERATOR mem;
} RetinaAac;

void *retina_aac_open(int rate, int channels, int bitrate, int adts) {
    RetinaAac *e = calloc(1, sizeof(*e));
    VO_CODEC_INIT_USERDATA ud;
    AACENC_PARAM p;
    if (!e) return NULL;
    voGetAACEncAPI(&e->api);
    e->mem.Alloc = cmnMemAlloc;
    e->mem.Copy = cmnMemCopy;
    e->mem.Free = cmnMemFree;
    e->mem.Set = cmnMemSet;
    e->mem.Check = cmnMemCheck;
    memset(&ud, 0, sizeof(ud));
    ud.memflag = VO_IMF_USERMEMOPERATOR;
    ud.memData = &e->mem;
    if (e->api.Init(&e->handle, VO_AUDIO_CodingAAC, &ud) != VO_ERR_NONE) {
        free(e);
        return NULL;
    }
    memset(&p, 0, sizeof(p));
    p.sampleRate = rate;
    p.bitRate = bitrate;
    p.nChannels = (short)channels;
    p.adtsUsed = (short)adts;
    if (e->api.SetParam(e->handle, VO_PID_AAC_ENCPARAM, &p) != VO_ERR_NONE) {
        e->api.Uninit(e->handle);
        free(e);
        return NULL;
    }
    return e;
}

/* One frame: 1024 * channels samples in; the coded frame out. Returns its size, or -1. */
int retina_aac_encode(void *h, const short *pcm, int nsamples, unsigned char *out, int outcap) {
    RetinaAac *e = h;
    VO_CODECBUFFER in, ob;
    VO_AUDIO_OUTPUTINFO info;
    memset(&in, 0, sizeof(in));
    memset(&ob, 0, sizeof(ob));
    memset(&info, 0, sizeof(info));
    in.Buffer = (VO_PBYTE)pcm;
    in.Length = (VO_U32)(nsamples * 2);
    if (e->api.SetInputData(e->handle, &in) != VO_ERR_NONE) return -1;
    ob.Buffer = out;
    ob.Length = (VO_U32)outcap;
    if (e->api.GetOutputData(e->handle, &ob, &info) != VO_ERR_NONE) return -1;
    return (int)ob.Length;
}

void retina_aac_close(void *h) {
    RetinaAac *e = h;
    if (!e) return;
    e->api.Uninit(e->handle);
    free(e);
}
