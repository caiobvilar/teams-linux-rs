# Cartão de perfil no hover — 2026-12-10

Estudo estático do MSIX. Nenhum bundle foi executado. O pacote Loki que desenha o cartão não está dentro do MSIX e não foi baixado: a configuração exige token Bearer.

## Alvo

- Pacote: Teams Windows work/school `26260.1717.5229.7049`
- Arquivo: `.research-cache/teams-26260.1717.5229.7049/MSTeams-x64.msix`
- SHA-256 do MSIX: `1bd28e184c0ec8572a8674560cd3f00e7cef002fe4471ccb9198f50d57391993`

| Membro | SHA-256 do JavaScript descompactado | Bytes |
| --- | --- | --- |
| `components-live-persona-card-3894003f93201caa.js` | `ba758a2b6a2e4be4e620eada7bfbf1fc4a44536dc736d0f213a401ecf9fa1b2f` | 3759 |
| `514039-d6529533dfe2b545.js` | `8fe307adf9fe6456691ca911c69071bfdd80de40a4f662ea1f6b0e25cf9dd744` | 123194 |
| `lpc-teams-bootstrapper-f76939e38c27dd47.js` | `f76939e38c27dd471cebc68e2c3706f7c556bfa5b8b4f9bdf7442d1991b880a5` | 132052 |
| `94828-e2c75ad789ed59f2.js` | `2e3de7740fe888009ca7dcebb40c52a186dcb8b0d78c701e8145dda177bb0170` | 152701 |
| `config-prod-960581273367874e.js` | `f5f8a4fec2e69b6bba6c5490d30fb983abd73854bccfdfb66e3a030b45ef4456` | 1468336 |

## O que a captura é

O cartão das capturas é o Live Persona Card v2 (LPC), um popover ancorado no avatar. O Teams não desenha “Enviar uma mensagem rápida”, “Reporta-se à”, “Exibir a organização” nem as correspondências do LinkedIn. Essas seções ficam no bundle `livepersonacard_with-react`, carregado em runtime.

O bootstrapper pede `{loki}/api/v1/livepersonacard/configuration?cultureName={cultura}` com `X-ClientType: Teams` e `Authorization: Bearer`. Sem token a resposta é `AuthTokenMissing`. As URLs públicas tentadas em `res.cdn.office.net` e `res-1.cdn.office.net` devolveram 404. As frases do cartão não estão no catálogo `livePersonaCard` do MSIX; esse catálogo só traduz presença (“Disponível”, “Visto por último”, ausência).

## Quando o cartão abre

No item da lista de chats (`callerInfo: "chat-list-item"`), o avatar entra em `LivePersonaCardHoverTargetV2` quando:

- o LPC já inicializou (`IsLivePersonaCardInitialized` e o alvo existe no `host`);
- há `userId`;
- a identidade da reunião não está mascarada;
- `enableEntityMoreInfo` está desligado;
- a fase da UI já passou do crítico.

`hidePersonaCard` é o inverso de `ChatListItemShowDelayedControlsContext` (padrão `true`). Com o contexto desligado, o hover não abre o cartão. O fechamento registrado é `mouseleave` no documento. O atraso do hover em si não está no MSIX; `avatarDoubleClickDelayInMs` é 500 e vale para o duplo clique, não para abrir o cartão.

## O que o host entrega ao cartão

Cabeçalho, a partir de `user(userId)` ou de `OneGQL_Person`:

- nome, cargo (`jobTitle` → `title`), departamento, local do escritório, empresa
- foto, e-mail, UPN, telefone e celular
- presença à parte: disponibilidade, atividade, visto por último, nota de status, ausência, turno

Consulta curta já usada pelo host: `getUsers` devolve `id`, `mri`, `objectId`, `userPrincipalName`, `email`, `displayName`, `jobTitle`, `department`.

`relationships` no fragmento da pessoa só alimenta cônjuge (`SPOUSE`). Gerente, organograma e LinkedIn não vêm dessa consulta. O host só repassa perfis que já tem quando `enableFetchOrgchartProfilesFromHost` está ligado (ligado em prod). O desenho do organograma e do LinkedIn é do LPC, via Loki.

## Ações ligadas em prod

`config-prod`, bloco People:

- chat, organograma, vídeo e áudio: botões do cabeçalho ligados
- LinkedIn: `enableLinkedInInLPC` e `enableExpandedViewInLPC` ligados
- mensagem rápida: `enableLpcMessageSendPipeline` ligado; o host envia texto com `sendMessage` (`messageType` texto, `clientMessageId`, ação `Create`) na conversa de `chatWithUser`
- denunciar contato: desligado (`disableLpcReportContactHeaderButton` e `enableReportContactInLPC`)
- LPC v2, painel horizontal da organização e explorador da organização: ligados

Ordem visual da captura, não a ordem do objeto de callbacks: conversa, organograma, vídeo, áudio, LinkedIn.

## Limite

Sem o bundle do LPC e sem um payload de organograma ou de LinkedIn, o cliente nativo pode repetir o hover, o cabeçalho, a presença, o e-mail e as ações de conversa e chamada. Não há, neste pacote, o texto nem o contrato de “Reporta-se à” ou das correspondências do LinkedIn.

## O que o cliente nativo desenha

O hover do avatar na lista de chats mostra nome, cargo em maiúsculas, departamento, presença, nota de status e e-mail somente quando esses valores existem. A busca de pessoas traz cargo e e-mail; departamento ainda não vem no `$select`. A linha da Ana no `--demo` usa cargo, departamento e e-mail fictícios (`ana.paula@example.com`) para o layout. Conversa e “Enviar uma mensagem rápida” selecionam o chat. Vídeo e áudio chamam só o chat já selecionado, e só quando não há chamada ativa; nos outros casos selecionam a linha, para não discar outra pessoa. `OpenChatCall` não separa vídeo de áudio. Organograma, “Reporta-se à” e LinkedIn não são desenhados.
