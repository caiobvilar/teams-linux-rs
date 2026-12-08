# Desfoque de fundo em GPU e NPU — 08/12/2026

## Escopo implementado

- Motor nativo em [src/background_blur.rs](../../src/background_blur.rs) integrado ao
  fluxo único de captura de câmera local ([src/video.rs](../../src/video.rs) e
  [src/call_video.rs](../../src/call_video.rs)), aplicando o desfoque uma única vez
  tanto para a prévia da pré-reunião quanto para o self-view e o envio remoto
  `libwebrtc-av` em chamada.
- Controles nativos (`Desligado` / `Padrão` / `Forte`) na pré-reunião e no painel
  de opções de câmera durante a chamada ([src/meeting.rs](../../src/meeting.rs)),
  com persistência em preferências ([src/preferences.rs](../../src/preferences.rs))
  e selo do acelerador ativo (`NPU`, `GPU` ou `CPU`).
- Alternância ao vivo via controle atômico sem reiniciar o dispositivo V4L2/FFmpeg
  nem derrubar a chamada. Quando `Desligado`, nenhum backend de GPU/NPU é alocado.

## Modelo e licenças

- Origem: Google MediaPipe Selfie Segmenter Landscape (`float16`, `144×256`,
  Apache-2.0, `sha256=490e9ea734313e0de10fa0cd9e3c6133e36ea4db2b7a49bde9ef019f72796b8e`).
- Conversor determinístico sem dependências externas:
  [scripts/export-blur-model.py](../../scripts/export-blur-model.py).
- Artefatos gerados:
  - `assets/models/selfie_segmenter_landscape.sseg` (`216.234` bytes,
    `sha256=edb75e607cd3eb44...`, 95 tensores, 94 operações fundidas, 106.401 pesos FP16)
    para os executores nativos `wgpu` e CPU.
  - `assets/models/selfie_segmenter_landscape.onnx` (`436.029` bytes,
    `sha256=53057c60e851ee68...`, opset 14 padrão com `ConvTranspose` sem custom op)
    para o backend OpenVINO NPU.
- Licença retida em `third-party-licenses/mediapipe-Apache-2.0.txt` e registrada em `NOTICE`.

## Arquitetura híbrida (NPU -> GPU -> CPU)

1. **NPU (OpenVINO C API via `libloading`)**: detecta `/dev/accel/accel0` (ou
   `TEAMS_OPENVINO_LIB`), carrega `libopenvino_c.so` em tempo de execução, verifica
   dispositivo `"NPU"` em `ov_core_get_available_devices`, compila o ONNX em `"NPU"`
   e executa uma inferência sintética de validação antes de ativar. Quando ativo, a
   NPU gera a máscara `144×256` e a GPU `wgpu` executa refinamento temporal, blur
   gaussiano separável e composição.
2. **GPU nativa (`wgpu` / Vulkan)**: compute shaders em
   [assets/shaders/background_blur_nn.wgsl](../../assets/shaders/background_blur_nn.wgsl)
   e [assets/shaders/background_blur_img.wgsl](../../assets/shaders/background_blur_img.wgsl)
   executam pré-processamento, as 94 camadas da rede neural com arena reutilizada por
   liveness (`2.160 KiB`), refinamento espacial 3×3 + suavização temporal EMA adaptativa,
   downscale 4×4 (`160×120`), blur gaussiano separável e composição final `640×480`
   em um único `CommandEncoder`. Rejeita adaptador software (`DeviceType::Cpu`).
3. **Fallback CPU**: executa o mesmo grafo `.sseg`, refinamento temporal e composição
   em Rust puro sem alocações por frame. Falha em tempo de execução na NPU/GPU cai
   automaticamente para CPU sem interromper a câmera.

## Medições reais no host (Fedora 45, Intel Core Ultra 9 185H)

- Hardware: Intel Arc Graphics (MTL, `/dev/dri/renderD128`, Vulkan 1.4 / Mesa 26.2.8)
  e Intel NPU (`8086:7d1d`, `/dev/accel/accel0`, módulo `intel_vpu` carregado).
- Runtime user-space da Intel NPU instalado em `~/.local/lib/openvino` via
  [scripts/prepare-npu-runtime.sh](../../scripts/prepare-npu-runtime.sh) (sem root e
  sem `LD_LIBRARY_PATH`): OpenVINO `2026.5.0` + Intel Linux NPU Driver `v1.39.1` +
  oneAPI Level Zero `v1.36.0`, com cache compilado (`CACHE_DIR`) em
  `~/.cache/teams-linux-rs/models/npu-cache` (`639.7 ms` na 1ª compilação, `8.1 ms`
  no carregamento em cache).
- Paridade numérica (mesmo frame sintético `640×480`, 36.864 elementos de máscara):
  - **NPU vs CPU**: `max_diff = 0.018968`, `mean_diff = 0.000041`
  - **GPU vs CPU**: `max_diff = 0.000008`, `mean_diff = 0.000000`
- Latência medida com `CARGO_PROFILE_TEST_OPT_LEVEL=3` em `640×480` (aquecimento separado,
  30 frames NPU+GPU, 30 frames GPU Standard, 20 frames GPU Strong, 5 frames CPU Standard):
  - **Intel NPU (inferência + pré-processamento)**: `p50 = 2.67 ms` (`1.52 ms` inferência pura na NPU)
  - **Intel NPU (segmentação) + GPU Intel Arc (blur/composição) — frame completo**: `p50 = 4.57 ms`, `p95 = 5.52 ms`
  - **GPU Intel Arc pura (Padrão)**: `p50 = 7.14 ms`–`17.04 ms` (variação conforme clock/carga da GPU)
  - **CPU fallback (Padrão)**: `p50 = 48.85 ms`–`50.30 ms`
  - **Memória VRAM do grafo GPU**: `2.160 KiB` (arena) + `415 KiB` (pesos)
- Testes: `cargo test --offline --quiet` (`883` passaram, `0` falhas, `6` ignorados),
  teste físico `gpu_matches_cpu_numerically_and_benchmarks_real_hardware` (`1/1` com NPU ativa),
  e build release `cargo build --release --offline --features libwebrtc-av` concluído.

## Limites e pendências

- A validação visual em câmera física no modo **NPU** e em reunião real do Microsoft Teams
  permanece pendente de confirmação manual pelo usuário (a versão em GPU já foi validada
  visualmente pelo usuário na webcam local).
