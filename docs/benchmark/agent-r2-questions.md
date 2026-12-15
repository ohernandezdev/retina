## Per question

`*` = one of the 11 preview questions. Accuracy is the mean over 2 reps on corrected labels; prev = the previous Retina run (2026-12-13, guide ec71561). Ratios are Retina / frozen FFmpeg; the calibrated wall ratio is the raw one divided by the r2 calibration factor (0.8534); in the per-type table the previous run wall ratio uses its own factor (0.61). Decode = what each rep's `retina` processes used (`-` = no `retina` process ran long enough to sample). **Bold** marks where FFmpeg is ahead.

| question | type | acc r2 | acc prev | acc FFmpeg | tokens r2 | tokens prev | tokens FFmpeg | tok ratio r2 | wall r2 s | wall prev s | wall FFmpeg s | wall ratio raw | wall ratio (cal.) | turns r2/FFmpeg | decode |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| fl_audio | audio | 1.0 | 1.0 | 1.0 | 51k | 51k | 63k | 0.81 | 9 | 8 | 8 | 1.17 | **1.37** | 5/5 | -/- |
| food24_audio_tail | audio | 1.0 | 1.0 | 1.0 | 29k | 29k | 62k | 0.47 | 5 | 5 | 12 | 0.43 | 0.51 | 3/5 | -/- |
| ice_audio | audio | 1.0 | 1.0 | 1.0 | 30k | 30k | 50k | 0.60 | 6 | 7 | 9 | 0.67 | 0.79 | 3/4 | cpu/cpu |
| surf15_audio | audio | 1.0 | 1.0 | 0.0 | 44k | 49k | 44k | **1.01** | 12 | 10 | 10 | 1.21 | **1.42** | 4/3 | cpu/cpu |
| t42_audio_stop | audio | 1.0 | 1.0 | 1.0 | 40k | 40k | 50k | 0.80 | 6 | 7 | 7 | 0.93 | **1.09** | 4/4 | -/- |
| fl_count | count | 1.0 | 1.0 | 1.0 | 31k | 45k | 49k | 0.62 | 8 | 10 | 13 | 0.58 | 0.68 | 4/4 | -/- |
| food24_count_ingredients | count | 1.0 | 1.0 | 1.0 | 64k | 41k | 53k | **1.22** | 29 | 11 | 48 | 0.61 | 0.72 | 7/5 | nvdec/nvdec |
| ski_count_cuts | count | 1.0 | 1.0 | 1.0 | 52k | 52k | 91k | 0.57 | 30 | 22 | 113 | 0.27 | 0.31 | 6/8 | nvdec/nvdec |
| surf25_count_shots* | count | **0.5** | 1.0 | 1.0 | 53k | 53k | 72k | 0.74 | 52 | 52 | 207 | 0.25 | 0.30 | 6/6 | nvdec/nvdec |
| t42_count_shots* | count | 1.0 | 1.0 | 1.0 | 45k | 46k | 50k | 0.90 | 94 | 23 | 66 | 1.42 | **1.67** | 4/4 | nvdec/nvdec |
| coast_describe | describe | 1.0 | 1.0 | 1.0 | 43k | 43k | 59k | 0.72 | 14 | 14 | 85 | 0.17 | 0.19 | 4/5 | nvdec/nvdec |
| d1_describe* | describe | 1.0 | 1.0 | 1.0 | 42k | 42k | 46k | 0.93 | 19 | 17 | 66 | 0.29 | 0.34 | 5/4 | nvdec/nvdec |
| fl_describe | describe | 1.0 | 1.0 | 1.0 | 42k | 37k | 45k | 0.94 | 12 | 12 | 21 | 0.58 | 0.68 | 4/4 | nvdec/nvdec |
| ice_describe | describe | 1.0 | 1.0 | 1.0 | 48k | 49k | 52k | 0.92 | 12 | 13 | 23 | 0.53 | 0.63 | 6/5 | nvdec/nvdec |
| kang_describe | describe | 1.0 | 0.5 | 1.0 | 42k | 43k | 70k | 0.61 | 14 | 14 | 42 | 0.33 | 0.39 | 4/6 | nvdec/nvdec |
| seg_describe | describe | 1.0 | 1.0 | 1.0 | 42k | 42k | 53k | 0.80 | 15 | 88 | 90 | 0.17 | 0.20 | 5/5 | nvdec/nvdec |
| ski_describe | describe | 1.0 | 1.0 | 1.0 | 37k | 42k | 60k | 0.62 | 14 | 15 | 42 | 0.34 | 0.40 | 4/6 | nvdec/nvdec |
| surf25_describe | describe | 1.0 | 1.0 | 1.0 | 37k | 32k | 53k | 0.71 | 15 | 12 | 51 | 0.30 | 0.35 | 4/5 | nvdec/nvdec |
| tr_describe | describe | 1.0 | 1.0 | 1.0 | 57k | 43k | 62k | 0.92 | 20 | 18 | 70 | 0.29 | 0.34 | 6/6 | nvdec/nvdec |
| coast_edit_last | edit | 1.0 | 1.0 | 1.0 | 69k | 131k | 92k | 0.75 | 56 | 79 | 283 | 0.20 | 0.23 | 8/9 | nvdec/nvdec |
| duck_edit | edit | 1.0 | 1.0 | 1.0 | 41k | 35k | 65k | 0.63 | 18 | 12 | 54 | 0.33 | 0.38 | 4/5 | nvdec/nvdec |
| food24_edit_sugar | edit | 1.0 | 0.5 | 1.0 | 82k | 87k | 116k | 0.71 | 47 | 28 | 94 | 0.50 | 0.59 | 8/11 | nvdec/nvdec |
| ice_edit | edit | 1.0 | 1.0 | 1.0 | 40k | 29k | 78k | 0.52 | 14 | 10 | 49 | 0.29 | 0.34 | 4/6 | nvdec/nvdec |
| surf15_edit_sun | edit | 1.0 | 0.5 | 1.0 | 64k | 101k | 97k | 0.66 | 42 | 48 | 326 | 0.13 | 0.15 | 6/8 | nvdec/nvdec |
| t42_edit_field | edit | 1.0 | 1.0 | 1.0 | 60k | 76k | 78k | 0.77 | 37 | 38 | 192 | 0.19 | 0.23 | 6/7 | nvdec/nvdec |
| coast_black | glitch | 1.0 | 1.0 | 1.0 | 40k | 40k | 50k | 0.80 | 29 | 21 | 110 | 0.26 | 0.31 | 4/4 | nvdec/nvdec |
| d1_fade* | glitch | 1.0 | 1.0 | 1.0 | 48k | 54k | 61k | 0.79 | 31 | 25 | 177 | 0.18 | 0.21 | 4/2 | nvdec/nvdec |
| kang_glitch | glitch | 1.0 | 1.0 | 1.0 | 64k | 72k | 66k | 0.96 | 50 | 44 | 59 | 0.86 | **1.01** | 6/5 | nvdec/nvdec |
| seg_white* | glitch | 1.0 | 1.0 | 1.0 | 30k | 36k | 35k | 0.84 | 22 | 23 | 91 | 0.24 | 0.28 | 3/3 | nvdec/nvdec |
| food24_read_card | read | 1.0 | 1.0 | 1.0 | 78k | 102k | 106k | 0.74 | 15 | 19 | 27 | 0.57 | 0.67 | 10/10 | nvdec/nvdec |
| o95_read_handle* | read | 1.0 | 1.0 | 1.0 | 76k | 260k | 361k | 0.21 | 20 | 68 | 211 | 0.10 | 0.11 | 10/25 | nvdec/nvdec |
| o95_read_place* | read | 1.0 | 1.0 | 1.0 | 65k | 56k | 77k | 0.84 | 38 | 35 | 135 | 0.28 | 0.33 | 8/7 | nvdec/nvdec |
| pr_read_credit* | read | 1.0 | 1.0 | 1.0 | 42k | 66k | 49k | 0.85 | 11 | 16 | 20 | 0.53 | 0.62 | 4/4 | nvdec/nvdec |
| seg_read_title | read | 1.0 | 1.0 | 1.0 | 54k | 162k | 54k | **1.01** | 11 | 41 | 12 | 0.95 | **1.11** | 7/6 | nvdec/nvdec |
| surf15_read_end | read | 1.0 | 1.0 | 1.0 | 44k | 41k | 51k | 0.87 | 6 | 74 | 78 | 0.08 | 0.09 | 5/4 | cpu/cpu |
| surf15_read_music* | read | 1.0 | 1.0 | 1.0 | 57k | 65k | 110k | 0.52 | 17 | 15 | 158 | 0.10 | 0.12 | 9/9 | nvdec/nvdec |
| t42_read_sign* | read | 1.0 | 1.0 | 1.0 | 66k | 87k | 77k | 0.85 | 13 | 15 | 30 | 0.43 | 0.50 | 8/6 | nvdec/nvdec |
| d1_when_loco | when | 1.0 | 1.0 | 1.0 | 43k | 103k | 91k | 0.47 | 58 | 25 | 246 | 0.24 | 0.28 | 4/8 | nvdec/nvdec |
| duck_when_strand | when | 0.5 | 0.5 | 0.0 | 86k | 108k | 117k | 0.73 | 24 | 30 | 76 | 0.31 | 0.37 | 10/10 | nvdec/nvdec |
| food24_when_title | when | 1.0 | 1.0 | 1.0 | 45k | 51k | 66k | 0.68 | 10 | 11 | 19 | 0.52 | 0.62 | 7/7 | nvdec/nvdec |
| o95_when_last | when | 1.0 | 0.0 | 1.0 | 70k | 79k | 107k | 0.65 | 56 | 29 | 267 | 0.21 | 0.24 | 8/1 | nvdec/nvdec |
| pr_when_credit | when | 1.0 | 1.0 | 1.0 | 58k | 66k | 96k | 0.60 | 16 | 19 | 72 | 0.22 | 0.25 | 7/9 | nvdec/nvdec |
| seg_when_cathedral | when | 1.0 | 0.5 | 1.0 | 100k | 51k | 142k | 0.70 | 80 | 20 | 315 | 0.26 | 0.30 | 10/11 | nvdec/nvdec |
| tr_when_gone | when | 1.0 | 1.0 | 1.0 | 66k | 52k | 71k | 0.93 | 15 | 13 | 58 | 0.26 | 0.30 | 8/6 | nvdec/nvdec |
| tr_when_loco* | when | 1.0 | 1.0 | 1.0 | 55k | 58k | 70k | 0.79 | 17 | 16 | 57 | 0.29 | 0.34 | 6/6 | nvdec/nvdec |

FFmpeg ahead: fl_audio (wall), surf15_audio (tok wall), t42_audio_stop (wall), food24_count_ingredients (tok), surf25_count_shots (acc), t42_count_shots (wall), kang_glitch (wall), seg_read_title (tok wall)
