# Chamada de teste oficial (Echo Bot) — 27/11/2026

## Origem e hashes
- Pacote analisado: `.research-cache/teams-26260.1717.5229.7049/MSTeams-x64.msix` (Microsoft Teams Windows work/school `26260.1717.5229.7049`, x64).
- `config-prod-960581273367874e.js.gz`: SHA-256 `9ce669b6ad589acfa35ea91192581f7bb9fad5bdc7a1d4be223ab6a73a405287`.
- `114419-5658b4e2d56443ff.js.gz`: SHA-256 `98017de6b42ee28507b569b7267b2fb29c3046cd2656e136f9b3807e89144830`.

## Contrato observado (estático)
1. A configuração de produção define `teamsEchoBotMri: "28:cf28171e-fcfd-47e4-a1d6-79460b0b3ca0"` e `showEchoBotCallButton: true` / `enableEchoBotCall: true`.
2. Em `114419-5658b4e2d56443ff.js.gz`, `placeEchoBotCall(userMri)`:
   - Obtém/cria a conversa 1:1 com `teamsEchoBotMri` via `conversationsAsyncService.getConversationWithV2(teamsEchoBotMri, userMri)` (no ChatService: `POST /v1/threads` com o usuário `8:orgid:<guid>` e o bot `28:cf28171e-fcfd-47e4-a1d6-79460b0b3ca0`).
   - Cria o intent de chamada para essa conversa e inclui o Echo Bot (`mri: "28:cf28171e-fcfd-47e4-a1d6-79460b0b3ca0"`, `type: "bot"`).
3. No cliente nativo (`src/graph.rs`, `src/meeting.rs`, `src/settings.rs`, `src/main.rs`):
   - `graph::ensure_echo_bot_chat` cria/obtém a thread 1:1 com `28:cf28171e-fcfd-47e4-a1d6-79460b0b3ca0` validando a mesma origem do ChatService e o formato `19:...` no cabeçalho `Location`.
   - `meeting::JoinLink::echo_bot(thread)` mantém o `callee` exato `28:cf28171e-fcfd-47e4-a1d6-79460b0b3ca0`, permitindo discar pelo fluxo nativo `call_join`/`native_call` já existente.
   - A página **Configurações → Dispositivos** expõe o botão **Fazer uma chamada de teste** (`Make a test call`), desabilitado sem sessão ou com outra chamada aberta.

## Limites e validação
- Evidência obtida por leitura estática dos bundles oficiais; não houve execução do aplicativo Windows nem chamada automática na conta do usuário.
- Testes locais cobrem criação/validação da thread do bot em servidor HTTP sintético, validação do `JoinLink::echo_bot` e abertura do fluxo a partir de Configurações → Dispositivos.
- A aceitação do Echo Bot pelo tenant real (incluindo resposta do áudio de eco e eventual necessidade de `addParticipant` após o ingresso) depende de validação voluntária em sessão real pelo usuário.
