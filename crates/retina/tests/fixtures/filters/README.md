# Filter measurement vectors

Facts measured by running the `ffmpeg` binary (FFmpeg 8) as a black box. The filters
were written to reproduce them; the unit tests check every row.

| File | What | Test |
|---|---|---|
| `fade-facts.json` | Levels of `fade` on synthetic yuv420p and rgb24 inputs (`gen_fade_src.py` writes them) | `ff::filters::fade::tests::levels_of_data_file` |
| `sine-table.csv` | The fixed-point sine `rotate` uses, one row per measured angle | `ff::filters::fixed_sine::tests::every_row_of_data_file` |
| `deep-offsets-measured-m8.txt`, `-m100.txt` | `scale`'s vertical rounding offsets for 9-12-bit sources (`measure_deep_offsets.py 8` and `100`) | `ff::scaler_design::tests::deep_offsets_match_measured_files` |

`ff::scaler_design::tests::all_tables_match_digest` checks the SHA-256 digest of
20,000 scaler tables: 2,000 size pairs, five kernels and two directions.
