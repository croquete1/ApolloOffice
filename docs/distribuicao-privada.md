# Instalação assinada e recuperação em Windows e Linux

O perfil privado exige uma assinatura Ed25519 independente ao arrancar. O primeiro pacote suporta Windows x64 e Linux x64. As duas instalações usam o mesmo par assinado e mantêm dados e credenciais separados. Este procedimento não publica artefactos nem autoriza uma alteração em produção.

## Separar a verificação, a compilação e a assinatura

1. Escolher o commit integrado e a versão estável do próprio fork após revisão, CI de push e aprovação da distribuição. Verificar a árvore limpa, a versão do Cargo, as dependências bloqueadas e as ferramentas de distribuição. A versão tem de subir para cada alteração de conteúdo. O identificador incorporado declara o commit usado pelo compilador. A origem dos executáveis também exige provas independentes da compilação e dos hashes.
2. Em cada sistema, criar o executável com a versão de Rust aprovada para distribuição. Definir `APOLLO_OFFICE_BUILD_COMMIT` apenas durante a compilação com os 40 dígitos hexadecimais minúsculos obtidos por `git rev-parse --verify HEAD`. Comparar com o commit aprovado antes de correr `cargo build --release --locked`. Em Windows executar `py -3 quality/check_release_identity.py target/release/apollo-office.exe $env:APOLLO_OFFICE_BUILD_COMMIT`. Em Linux executar `python3 quality/check_release_identity.py target/release/apollo-office "$APOLLO_OFFICE_BUILD_COMMIT"`. Guardar versão, SHA do código, plataforma, arquitetura, tamanho e SHA-256 independentemente da pasta de entrada. O CI de PR testa a combinação proposta com a base. O commit do teste pode ser sintético.
3. Reservar um verificador Apollo Office auditado fora da pasta de distribuição. Confirmar o SHA-256 desse programa por um canal independente antes da primeira execução. Na primeira instalação, compilar o verificador a partir de código revisto, confirmar os resultados em ambiente isolado e registar o hash autorizado. Nunca executar um programa por verificar para validar a sua própria entrega.
4. Num ambiente Linux de assinatura isolado, reunir apenas as cópias regulares `apollo-office-linux-x64` e `apollo-office-windows-x64.exe`. Exigir diretórios privados, sem links ou permissões de escrita para terceiros. A chave Ed25519 permanece no ambiente de assinatura. Definir `APOLLO_SIGNING_KEY_FILE` com um caminho absoluto externo ao projeto e ao pacote, ficheiro PEM privado do operador com modo 0400 ou 0600. A chave tem de estar acessível ao OpenSSL sem interação. Nunca colocar o seu conteúdo em variáveis, comandos, registos ou serviços. O ambiente da aplicação recebe só `APOLLO_OFFICE_UPDATE_PUBKEY`, a chave pública Ed25519 em 64 caracteres hexadecimais minúsculos, verificada por canal independente.

O comando seguinte usa os valores aprovados por esse processo. O destino deve ser uma pasta nova. Requer Python 3.11 ou superior e OpenSSL com Ed25519. O signatário exige o verificador e os hashes autorizados como entradas separadas.

```bash
python3 -I scripts/sign_private_release.py \
  --directory "$ENTRADA" --destination "$PACOTE" \
  --version "$VERSAO" --source-commit "$COMMIT_APROVADO" \
  --verifier "$VERIFICADOR" --verifier-sha256 "$HASH_VERIFICADOR" \
  --linux-sha256 "$HASH_LINUX" --windows-sha256 "$HASH_WINDOWS"
```

O verificador lê os cabeçalhos PE e ELF, a máquina x86-64, as permissões dos segmentos, o ponto de entrada e a identidade única incorporada. O [formato PE](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format) e o [formato ELF](https://man7.org/linux/man-pages/man5/elf.5.html) são inspecionados sem carregar o programa. O signatário assina os bytes exatos de `latest.json` com [OpenSSL](https://docs.openssl.org/3.5/man1/openssl-pkeyutl/) e exige confirmação pelo verificador. O pacote resulta em quatro ficheiros. A assinatura fica em `latest.json.sig` em Base64. O formato `apollo-office.private/v1` fixa o repositório, versão, commit, nomes, tamanhos e SHA-256. A chave pública é sempre externa.

### Confirmar os recursos da compilação

Executar `cargo test --release --locked --bin apollo-office release_embedded_` em cada sistema. Comparar a lista completa, os bytes e o SHA-256 de cada recurso de `ui/` e `prompts/`. Os testes no perfil de distribuição verificam também se as datas de criação e alteração incorporadas são zero. O perfil de desenvolvimento lê o disco diretamente.

O [CI em Windows e Ubuntu](../.github/workflows/ci.yml) exige que `ai::release_embedded_prompts_match_sources` e `web::release_embedded_ui_matches_sources` passem exatamente uma vez no perfil de distribuição. Uma seleção sem testes pode terminar com código zero. Se os nomes mudarem, atualizar o filtro e a verificação de presença no mesmo lote.

A compilação usa [datas determinísticas de rust-embed](https://docs.rs/crate/rust-embed/8.13.0/features#deterministic-timestamps). O [script de compilação](../src/release_build.rs) indica ao Cargo [quais as pastas a observar](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed) e aplica `/Brepro` apenas ao executável de distribuição para Windows MSVC. Nesse formato, o [indicador REPRO](https://learn.microsoft.com/en-gb/windows/win32/debug/pe-format#debug-directory-image-only) significa que a marca do cabeçalho pode derivar dos dados. Usar a data do registo de compilação para o histórico.

Para reproduzir o ensaio, manter constantes a revisão, `APOLLO_OFFICE_BUILD_COMMIT`, as dependências, a plataforma, os caminhos e as versões de Rust, SDK e linker. Numa cópia descartável, alterar apenas a data de modificação de `ui/body.js`, forçar nova compilação do pacote e comparar o executável integral. Repor a data e repetir. Em seguida, adicionar um recurso de teste em cada pasta, compilar sem limpar a cache e confirmar a sua inclusão. Após remover esses dois recursos, confirmar que regressa o SHA-256 inicial. Nunca distribuir os binários deste ensaio.

## Registar a primeira instalação

Fazer primeiro em dados descartáveis. Suspender admissões, terminar o trabalho ativo e desligar o daemon anterior. Verificar a cópia consistente de dados, configuração e credenciais recuperáveis antes de migrar uma instalação existente. Usar uma conta de serviço própria e diretórios locais privados, separados para executável, dados e pacote. Em Windows criar os diretórios com o verificador atualizado e confirmar as ACL da conta de serviço, Administradores e SYSTEM. Consultar [migração, cofre e permissões](instalacoes-privadas.md#armazenamento-e-migração). Em Linux usar o proprietário do serviço e modo 0700. Evitar raízes de volumes, diretórios partilhados e sincronizados. Em ambos os sistemas, guardar a chave pública de confiança na configuração do serviço e do operador de manutenção.

Verificar cada pacote com o programa de confiança. Copiar apenas o executável da plataforma para uma pasta dedicada e vazia. Antes de o executar, comparar o SHA-256 da cópia com o valor assinado devolvido pelo verificador. O registo é idempotente para o mesmo comprovativo, recusa a substituição de um registo diferente e exige o serviço parado.

### Linux

```bash
set -euo pipefail
test "$(sha256sum "$VERIFICADOR" | cut -d' ' -f1)" = "$HASH_VERIFICADOR"
manifesto="$("$VERIFICADOR" verify-release --directory "$PACOTE" --version "$VERSAO" --source-commit "$COMMIT_APROVADO")"
esperado="$(printf '%s' "$manifesto" | python3 -c 'import json,sys; print(json.load(sys.stdin)["files"]["apollo-office-linux-x64"])')"
"$VERIFICADOR" --data "$BINARIO_DIR" init-storage
app="$BINARIO_DIR/apollo-office"
install -m 0700 -- "$PACOTE/apollo-office-linux-x64" "$app"
test "$(sha256sum "$app" | cut -d' ' -f1)" = "$esperado"
"$app" --data "$DADOS" register-release --directory "$PACOTE" --version "$VERSAO" --source-commit "$COMMIT_APROVADO"
"$app" --data "$DADOS" inspect-host --installed-release --sqlite-runtime
"$app" --data "$DADOS" status
```

### Windows PowerShell

```powershell
$ErrorActionPreference = 'Stop'
if ((Get-FileHash -LiteralPath $Verificador -Algorithm SHA256).Hash -ne $HashVerificador) { throw 'Verificador incorreto' }
$opcoes = @('--directory', $Pacote, '--version', $Versao, '--source-commit', $CommitAprovado)
$texto = & $Verificador verify-release @opcoes
if ($LASTEXITCODE) { throw 'Pacote recusado' }
$esperado = ($texto | ConvertFrom-Json).files.'apollo-office-windows-x64.exe'
& $Verificador --data $BinarioDir init-storage
if ($LASTEXITCODE) { throw 'Diretório privado indisponível' }
$app = Join-Path $BinarioDir 'apollo-office.exe'
Copy-Item -LiteralPath (Join-Path $Pacote 'apollo-office-windows-x64.exe') -Destination $app
if ((Get-FileHash -LiteralPath $app -Algorithm SHA256).Hash -ne $esperado) { throw 'Executável divergente' }
& $app --data $Dados register-release @opcoes
if ($LASTEXITCODE) { throw 'Registo recusado' }
& $app --data $Dados inspect-host --installed-release --sqlite-runtime
if ($LASTEXITCODE) { throw 'Comprovativo da instalação recusado' }
& $app --data $Dados status
if ($LASTEXITCODE) { throw 'Verificação recusada' }
```

A instalação guarda `installed-release.json` com os bytes assinados e a assinatura. O serviço confirma a assinatura e a identidade do executável antes de abrir o SQLite. Um registo ausente no perfil privado, um ficheiro adulterado ou uma chave pública divergente bloqueia o arranque. Um serviço assinado recusa a variável reservada à chave privada. A remoção de um comprovativo válido não é um método de atualização. Uma mudança de chave ou de máquina exige uma migração aprovada e ensaiada com cópias independentes.

Com o serviço parado, compare `installed_release.manifest_sha256` nos dois equipamentos com o SHA-256 dos bytes assinados do manifesto do pacote. A versão e o commit têm de ser os aprovados. Confirme o nome e o SHA-256 de cada executável na respetiva entrada. O comando recusa um comprovativo ausente ou alterado, uma atualização pendente e uma identidade diferente da compilada. Não cria a pasta de dados, não altera permissões e não abre o SQLite. A [verificação conjunta](instalacoes-privadas.md#verificar-os-comprovativos-locais) inclui as opções de worker e VPN. As observações são pontuais. Prevalecem o manifesto assinado e as verificações de arranque.

## Atualizar e recuperar

- Para o canal local, configurar `APOLLO_OFFICE_UPDATE_DIR` com um caminho absoluto para o diretório contendo só os quatro ficheiros do novo pacote. Preparar o diretório fora da vista do serviço e trocar a configuração com o serviço parado ou publicar a pasta completa atomicamente. Manter a versão anterior em separado.
- Em alternativa, configurar `APOLLO_OFFICE_UPDATE_URL` com uma origem HTTPS aprovada. Não definir as duas variáveis. A origem personalizada tem de entregar diretamente os ficheiros. O canal de [releases do fork](fork-updates.md) permite apenas o percurso do próprio repositório, com tag `fork-vX.Y.Z` e entrega pelo serviço de ficheiros do GitHub. Não usar a distribuição Linux antiga como pacote privado. Uma instalação antiga sem perfil privado continua a poder usar o canal Linux anterior.
- Depois de validar o pacote em ambas as plataformas, consultar atualizações no painel. Confirmar a versão e suspender o escritório antes da aplicação manual. O atualizador automático exige adesão explícita. Aguardar o fim dos trabalhos e das operações de merge. A aplicação volta a verificar a autorização, o canal, o manifesto e a cópia preparada quando já não há tarefas ativas e o SQLite está reservado.
- Um manifesto autenticado mais recente invalida a cópia anterior mesmo que falhe a transferência. Uma alteração de conteúdo para a mesma versão é recusada. Guardar a base de dados e todos os comprovativos com as proteções do serviço. Um restauro de todo o disco também pode restaurar o histórico de versões. Comparar sempre com o registo externo aprovado.
- Cada nova atualização guarda o executável anterior, a base, o recibo e as provas assinadas em `update-backup-v2-…`. Antes da substituição, o serviço grava o SHA-256 dos bytes de `recovery.json` no marcador `update-pending.json`. Confirma a mesma cópia antes do relançamento, do acesso à base ativa, da confirmação de saúde e da reversão. Mantém as verificações de permissões e das assinaturas Ed25519. Quando a versão anterior estava registada com assinatura, o recibo inclui também `previous_release_sha256`, que vincula a prova verificada dessa versão. Uma exportação destacada precisa do ficheiro `installed-release.json` correspondente e da chave pública de confiança, mesmo sem a configuração do serviço.
- Guardar o nome da cópia e o SHA-256 apresentado na criação num registo protegido fora do serviço. Depois da confirmação, `status` mostra os valores da última atualização confirmada a partir de `upd_confirmed`. A substituição completa do armazenamento também pode substituir esse registo local. Usar o comprovativo guardado pelo operador. Nunca recalcular o valor esperado a partir da cópia a validar.
- Para ensaiar o restauro, usar o verificador de confiança com `recover-update --backup CAMINHO_DA_COPIA --receipt-sha256 SHA256_GUARDADO --destination NOVO_DIRETORIO` e a chave pública independente. Omitir o resumo apenas para cópias antigas de formato 1, que não o registavam. Nesse caso, conferir separadamente a origem da cópia com a salvaguarda externa antes de restaurar. Confirmar o conteúdo da pasta exportada, as permissões, a fila e os recibos antes da retoma. A exportação nunca substitui os dados ativos. As configurações externas, o cofre de credenciais e as chaves de VPN exigem salvaguarda separada sob controlo do operador.
- Concluir ou reverter a atualização em curso antes de mudar de versão. Os marcadores e recibos antigos são aceites em conjunto. Uma versão antiga não consegue processar um marcador de formato 2. Não alterar o marcador, renomear a pasta nem editar o recibo para forçar a recuperação. Perante uma divergência parar e verificar o registo independente e a cópia original. O marcador `update-pending.json` só é retirado após confirmação de saúde ou recuperação verificada. Uma falha de integridade impede o restauro. Um primeiro arranque sem confirmação obriga à reversão antes de iniciar novos trabalhos. Preservar a pasta `update-failed-…` e o marcador `update-rejected.json` para diagnóstico. A reversão mantém o escritório em pausa e recusa o mesmo executável falhado. Corrigir a causa e publicar uma nova versão antes de tentar novamente.

### Integridade da base e do restauro

Na instalação, o serviço reserva a escrita e verifica a base antes de `VACUUM INTO`. Depois verifica a cópia e exige a mesma versão de esquema. Uma reconstrução dos índices durante a cópia poderia ocultar um erro na origem. Nos dois formatos de recuperação, a verificação de [integridade e índices](https://sqlite.org/pragma.html#pragma_integrity_check) tem de devolver uma única linha `ok` e a de [chaves estrangeiras](https://sqlite.org/pragma.html#pragma_foreign_key_check) não pode devolver linhas. O primeiro erro impede a aceitação. A identidade assinada da versão e a correspondência dos ficheiros continuam a ser verificadas separadamente.

No primeiro arranque, o serviço verifica a base migrada, grava o recibo de saúde e confirma a leitura na mesma transação de escrita. Se falhar, o processo tenta repor o par anterior validado. Se a cópia também falhar, mantenha o serviço parado e preserve a cópia, o marcador e a base ativa. Procure uma salvaguarda independente e valide-a em isolamento. Preserve todos os registos, os índices e os hashes originais para diagnóstico. Meça a duração com uma cópia representativa antes de definir a janela de manutenção. As verificações podem demorar mais em bases grandes.

## Prova de aceitação

Usar duas versões assinadas para ensaio, com instalações e chaves de teste. Em cada sistema correr o comando seguinte e repetir com `--automatic`. O ensaio manual valida o armazenamento de uma credencial fictícia, a falta da chave, a recuperação e a remoção. Em Windows também cria e apaga uma entrada sintética no Gestor de Credenciais com nome aleatório único. Exige uma conta de ensaio local com perfil carregado. O segundo ensaio aguarda os dois intervalos reais de 60 segundos do serviço. O executável de verificação tem de ser independente e o serviço de teste nunca recebe a chave privada. Usar `py -3` em Windows e adaptar a sintaxe das variáveis à consola local.

Quando o pacote anterior já cria cópias de formato 2, acrescentar `--require-bound-recovery` nas duas execuções. Assim, perder o vínculo entre a cópia e a confirmação faz falhar o ensaio. Repetir em separado com o último pacote aprovado que ainda produza o formato 1 durante a migração. O ensaio retira a prova da versão anterior da exportação de teste, exige a recusa antes de criar a pasta de destino e volta a exportar com a prova original.

```bash
python3 quality/private_release_acceptance.py \
  --verifier "$VERIFICADOR" --verifier-sha256 "$HASH_VERIFICADOR" \
  --previous "$PACOTE_ANTERIOR" --previous-version "$VERSAO_ANTERIOR" --previous-commit "$COMMIT_ANTERIOR" \
  --candidate "$PACOTE" --candidate-version "$VERSAO" --candidate-commit "$COMMIT_APROVADO"
```

O ensaio usa uma pasta descartável, um serviço local sem credenciais, uma fila suspensa e um recibo de Actions sintético. Confirma a assinatura das duas versões, testa adulteração de ficheiros, arquiteturas, chaves e links, instala pelo processo real e volta a autenticar-se. Após o arranque confirmado, introduz um marcador de arranque interrompido para testar a recuperação da cópia acabada de criar. Confirma a recusa de comprovativo alterado, o executável restaurado, o estado anterior e o estado falhado retido. Esta prova é local. Repetir com os binários finais e os mecanismos de serviço, conta, sistema de ficheiros, rede e proteção do equipamento de destino antes de aprovar a produção.

Nos dois percursos, `quality/private_release_acceptance.py` exige que o daemon confirme o recibo em SQLite antes de abrir o executável preparado. O recibo tem de coincidir com a versão, o canal, o manifesto completo, a assinatura e os resumos esperados antes e depois do cálculo de SHA-256. No ensaio automático, a visibilidade do ficheiro por si só é insuficiente. A espera pelo commit conserva o limite de 100 segundos. Uma recusa de leitura, uma divergência ou a perda do recibo interrompem o ensaio.

A versão candidata deve suportar `inspect-host --installed-release --sqlite-runtime`. Confirme a origem do SQLite incluído nos dois executáveis antes de testar os dados restaurados. O percurso manual testa também o carregamento de uma chave efémera de VPN com OpenSSL. Em Linux usa `/usr/bin/openssl`. Em Windows usa o OpenSSL do Git instalado em `C:\Program Files\Git\usr\bin`. Em Windows, o ensaio cria entradas temporárias para o cofre e a VPN com identificadores aleatórios. Confirma o destino, o conteúdo e a persistência local antes da remoção. Nunca use as credenciais do serviço para este ensaio.

## Evidência local de 26/12/2026

Executados os percursos manual e automático com dois pacotes de ensaio. Usaram versões e identificadores de compilação sintéticos diferentes. O candidato inclui a política de fornecedores, a proteção dos pedidos de ferramentas o isolamento do diagnóstico e a verificação do worker no primeiro arranque. Em Windows, uma credencial de ensaio foi criada com persistência local, verificada e removida. A chave Ed25519 foi criada apenas para o ensaio num ambiente Linux sem rede. O signatário recusou uma chave pública divergente e um ficheiro de chave acessível ao grupo. Nenhum pacote foi publicado.

| Artefacto | SHA-256 do ensaio anterior | SHA-256 do ensaio candidato |
| --- | --- | --- |
| Windows x64 | `03ce127fda63abb20d1a675e14a03add4836edc77b8ef9faacff20cd2c23f44c` | `5782ef41908924f51b4a9a21e7e5c320c001e5a7fe89332cd70318686b3c1eba` |
| Linux x64 | `d9bdede19fb59d1f09f6ff846a546f58da78eda032851b14caf66469e60ea576` | `bd5dd660d9e6038a395080cd6d9be27bb7a7697117506a4c66097e4fedba2a70` |
| Manifesto | `91ca4bd39ab91e4279a0abfc375d90deebfb4a2ab276264a143be284352a8a62` | `b194983453bff169440f9a03abc3aa7d4dc896ab295d484ca248c61906b464d1` |
| Assinatura | `317724069b1f78e96bb7606d2cfaee744350fcedff5f42e608517b8ef4d3aa42` | `a7b73f5e92bf90e4825a9dd00927fa0164a0f9f7b14e4b0d0696b90347148b56` |

Nos dois sistemas o serviço recusou a aplicação manual sem pausa, detetou a alteração do executável preparado e confirmou a versão instalada após reinício. O percurso automático partiu de uma instalação ativa. Ambos preservaram a fila e o recibo em SQLite e recuperaram a cópia anterior em pausa após simular o arranque interrompido. Em Windows o ensaio correu fora de um serviço registado. Em Linux correu num contentor isolado. Estes hashes servem apenas para identificar o ensaio.

No percurso manual foi ainda simulado um primeiro arranque privado sem Docker disponível, com dados deliberadamente incompatíveis com SQLite. A cópia com ACL herdada em Windows ou modo 0750 em Linux foi recusada. O executável e os dados permaneceram intactos. Repetido o cenário com a exportação protegida de `recover-update` e a prova do candidato, o processo detetou a indisponibilidade do worker antes de abrir a base, guardou os bytes da base falhada e restaurou a versão anterior e a fila. A configuração impediu o acesso a credenciais do operador neste cenário. O ensaio de arranque interrompido confirmou à parte a retoma autenticada em pausa e a recusa de nova tentativa.
