# Validação da imagem do worker

O serviço Windows e o serviço Linux usam o mesmo [worker Linux](../src/worker.Dockerfile). Os testes descritos abaixo correram no Docker Desktop com Linux amd64. Cada instalação precisa de validar a sua imagem concreta, o motor, o kernel ativo, os volumes, os comandos dos projetos autorizados e a recuperação. Não há aprovação para produção.

## Aprovação do worker antes de qualquer trabalho privado

O painel pode operar com o worker suspenso. A habilitação local exige uma aprovação de segurança válida para a imagem nesse motor. Cada motor tem de ser ensaiado. A assinatura do executável e os restantes critérios de produção continuam obrigatórios.

1. Prepare um cliente Docker local e um diretório privado novo para a análise. Não monte credenciais no scanner. Confirme a versão da receita, o ID integral, a plataforma e as camadas. Execute [o controlo de distribuição](../quality/worker_release_gate.py) com `cargo-audit 0.23.0` no `PATH` de confiança. A instalação precisa da opção [`--features binary-scanning`](https://docs.rs/crate/cargo-audit/0.23.0/features). O comando `cargo-audit audit --deny warnings --format json bin --help` verifica essa capacidade antes de consultar o Docker ou criar a pasta de provas. O processo confirma o caminho e o conteúdo do auditor em cada execução. A origem do executável continua a exigir validação independente. Use o ID observado por `docker image inspect`. A variável `id` representa esse valor nas instruções abaixo. O diretório final não pode existir.
2. Em Linux execute `python3 -I quality/worker_release_gate.py "$id" "$work/trivy"`. Em Windows execute `py -3 -I quality/worker_release_gate.py $id "$work\trivy"`. Confirme o código de saída, incluindo `$LASTEXITCODE` no PowerShell. A ferramenta consulta bases recentes, verifica a exportação e relê o inventário e os dados independentes. Perante qualquer erro, pare. Preserve as provas e mantenha o worker suspenso.
3. Só um resultado integralmente aprovado pode seguir para assinatura. A presença de `worker-security.json` por si só é insuficiente. Confirme `worker_security_passed=true`, zero alertas altos ou críticos do Trivy, `review_required=[]`, `unclassified=[]` e auditorias válidas para os três binários Rust. `production_authorized` tem de ser falso. Recuse bases expiradas, resultados de outra imagem e leituras históricas como substituto de uma consulta atual.
4. Num ambiente de confiança independente, compare a prova com o artefacto aprovado, os resultados dos testes e os hashes. Verifique a origem do relatório e a identidade do verificador por canal independente. Um hash fornecido apenas com o ficheiro não o autentica. Transfira o relatório sem alterar os bytes. Nunca leve a chave privada ao scanner, ao serviço ou à imagem.

### Assinar e verificar

Use a estação de assinatura Linux desligada da rede, Python 3.11 ou superior, OpenSSL, o [assinador](../scripts/sign_worker_security.py) revisto e uma cópia independente do verificador Linux. Todos os caminhos são absolutos, em diretórios privados, sem ligações simbólicas. A cópia do verificador deve ter uma única ligação e modo 0700. Reserve um diretório só para o relatório. Mantenha a chave privada fora do checkout e separada da entrada, da saída e do verificador. Configure `APOLLO_SIGNING_KEY_FILE` e a chave pública Ed25519 independente `APOLLO_OFFICE_UPDATE_PUBKEY` conforme o [procedimento de distribuição](distribuicao-privada.md). Não use chaves de teste.

Com os caminhos e SHA-256 já validados e um destino novo, execute

```bash
set -euo pipefail
umask 077
python3 -I scripts/sign_worker_security.py \
  --report "$report" --report-sha256 "$report_sha256" --image-id "$id" \
  --verifier "$verifier" --verifier-sha256 "$verifier_sha256" \
  --destination "$approval"
```

O verificador valida a declaração antes da assinatura e volta a verificar a assinatura antes da publicação local do ficheiro. Registe o SHA-256 da aprovação. Transfira apenas a aprovação e as provas necessárias para um diretório protegido da conta do serviço. Compare o SHA-256 recebido e valide a declaração nessa conta com `./apollo-office verify-worker-approval --image-id "$id" --file "$approval"` ou `.\apollo-office.exe verify-worker-approval --image-id $id --file $approval`. Use o verificador de confiança com a chave pública configurada. O comando devolve a declaração validada. Compare os bytes com o relatório aprovado, sem os recodificar.

Depois de instalar a aprovação na conta do serviço, configure `APOLLO_OFFICE_WORKER_IMAGE_ID` e `APOLLO_OFFICE_WORKER_APPROVAL`. Execute `inspect-host --approved-worker` com o binário de confiança. A consulta requer assinatura válida antes de chamar Docker, compara o ID, a arquitetura, a sequência exata de camadas e a revisão das ferramentas com a imagem local e relê a aprovação. Confira `worker_approval.approval_sha256` com o SHA-256 do ficheiro instalado e verifique `checked_at` e `expires_at` em segundos Unix. Um relatório em falta, uma retirada ou uma aprovação expirada deixam esta verificação sem resultado. A análise integral, a comparação dos bytes da declaração e os [testes na instalação](instalacoes-privadas.md#verificar-os-comprovativos-locais) continuam obrigatórios.

A validade termina no primeiro dos seguintes prazos, em UTC. A data da próxima atualização do Trivy, 24 horas desde a atualização da sua base, 24 horas desde a modificação do arquivo OSV ou sete dias desde a atualização do RustSec. Uma data futura ou a igualdade com o instante de expiração impede a utilização. Planeie a nova análise e assinatura antes desse prazo. Para renovar a mesma imagem com as mesmas camadas, instale o novo ficheiro já verificado de forma atómica no mesmo caminho, mantendo as proteções. O processo em execução recusa voltar a uma declaração anterior à última aceite. A proteção contra reversões entre reinícios depende também da custódia da aprovação, do relógio e dos registos operacionais.

## Disponibilidade do inventário

O [CI de 78abed2](https://github.com/croquete1/ApolloOffice/actions/runs/52036171172) passou em Windows e Ubuntu. O [artefacto](https://github.com/croquete1/ApolloOffice/actions/runs/52036171172/artifacts/17954390291) contém 62 ficheiros e tem SHA-256 `b11ed9a8ca3ec97fc7d7c864df6bb3f7e8e74d412cf61d6596a673650efb7932`. Imagem `sha256:f0d556d79a68e52f395c01f42037d27b5d136aaffe79525799b4d4ad31e6d78b`, configuração `sha256:3c2f37d897ebe99139031068a7208adff9518c24db17fec09d0583763e1e4317`, arquivo Docker `sha256:e763f655c5eb7f8d2d4f3f6dbee32ee792313b75560f1ee4757336821e317bd5`. Base Trivy de 27/12/2026 às 01h17m07 UTC, descarregada às 04h06m33 UTC. O SHA-256 de `result.json` é `df70a3c8d0ba80e687df076027a22bb49a913d49006f3e5a7a73b036fe9b3ea6`. Os grafos de fnm e pnpm, os 55 registos CVE e os inventários foram verificados de novo. O Trivy registou zero alertas e a consulta independente nove altas. Esta imagem ainda usava o Cargo da distribuição Rust.

O [CI de d77e12a](https://github.com/croquete1/ApolloOffice/actions/runs/52088196327) parou após HTTP 503 repetido no terceiro registo CVE. A recolha atual com vários identificadores resolve a [referência oficial](https://docs.github.com/en/rest/git/refs#get-a-reference) de `CVEProject/cvelistV5` por HTTPS em `api.github.com` e pede a `codeload.github.com` um [ZIP do commit exato](https://docs.github.com/en/repositories/working-with-files/using-files/downloading-source-code-archives). Não requer credencial. Reservar até 2 GiB para o ZIP temporário e memória para processar o diretório. A descarga é limitada a 420 segundos, com verificações durante a leitura. Uma falha interrompe a recolha. O modo com um único identificador continua a pedir esse registo diretamente a `raw.githubusercontent.com`.

O verificador exige o mesmo SHA no objeto da API, na resposta de descarga, no [comentário do ZIP](https://git-scm.com/docs/git-archive) e no prefixo das entradas. Limita o diretório a 160 MiB, o inventário a um milhão de entradas e o tamanho descomprimido declarado a 8 GiB. Recusa duplicados e caminhos ambíguos. Lê apenas `cves/delta.json` e os registos necessários, até 8 MiB por registo e 128 MiB por seleção. Exige publicação sem erros, contagem coerente e idade até uma hora. Volta a verificar o SHA-256 do arquivo e guarda commit, tamanho, hash e hora em `independent.json`. A releitura de distribuição exige a mesma prova. O ZIP é temporário e a reprodução histórica usa os registos guardados. O hash identifica os bytes recolhidos e a confiança na publicação depende da origem HTTPS.

A recolha das 12h05 UTC de 27/12 usou o [commit 9027f50](https://github.com/CVEProject/cvelistV5/commit/9027f50826fdaf06f0182c4aa47dd6600f3f52b8), publicado em `delta.json` às 12h00m31 UTC. Os 55 CVE foram lidos a partir de um ZIP de 818 690 319 bytes com SHA-256 `4429f02f4f041bf0fa8bebcad2ed3428324f95f7e5a10223632756f2a012cc2a`. A releitura offline confirmou o resultado. A receita e a cobertura mantêm-se.

### Atualização do pacote Python em 29/12/2026

O Wolfi publicou `python-3.13 3.13.18_git20261228-r0`. A verificação final da imagem exige a revisão exata e recusou a compilação sem cache da main `703c862` antes de criar o worker. A revisão anterior era `3.13.18_git20261215-r0`.

A receita dos dois pacotes passa do commit CPython `c710551691189c331c5e0f58b88195fcfb7f82ee` para `4e9d319209dbc1365f50d4e7da4335976f70a542`. O [intervalo](https://github.com/python/cpython/compare/c710551691189c331c5e0f58b88195fcfb7f82ee...4e9d319209dbc1365f50d4e7da4335976f70a542) tem um único commit, limitado a `Android/testbed/settings.gradle.kts`. Os patches Wolfi são os mesmos. Em amd64 e arm64, os pacotes `python-3.13` e `python-3.13-base` contêm os mesmos ficheiros. Só diferem os binários recompilados e os metadados do pacote. A base de avisos do Wolfi não associa correções novas a esta revisão. As correções comprovadas pelos ensaios Python mantêm-se e continuam a ser exercidas na imagem final.

### Receita 2026.12.27.2 com Cargo reconstruído

O Trivy 0.77.0 usou a base de 27/12 às 07h16m26 UTC, descarregada às 13h41m22 UTC. A imagem contém 361 pacotes Wolfi, 169 componentes Node e dez binários Go. A análise separada do XDo identificou dois pacotes Debian. Zero alertas de qualquer gravidade nas duas leituras. Os grafos Rust contêm 315 entradas do Cargo, 259 do fnm e 651 do pnpm. O Trivy confirmou gix 0.91.0 e gix-transport 0.63.0. Não surgiu `chrono`. A leitura das camadas percorreu 1 476 ficheiros ELF, 224 arquivos e o cabeçalho verificado de libstdc++. Confirmaram-se os 15 ficheiros ativos no contentor parado.

O auditor de Windows e uma compilação separada para Linux verificaram os mesmos três executáveis sem os iniciar. Coincidiram os hashes e os grafos de dependências incorporados. Ambos consultaram a revisão RustSec `3efcfee55d810116c8a14adfd04077b56cf006b0`, com 1 691 avisos. As duas verificações usaram `--deny warnings` e confirmaram a correspondência dos grafos de execução com o Trivy. Os quatro ficheiros de dependências também passaram nos dois sistemas. O ensaio Linux correu num contentor local sem privilégios.

A CLI de diagnóstico confirmou o motor e a imagem exata. Passaram os testes de permissões e dos consumidores Python. Em Docker Desktop, o ensaio privado confirmou o isolamento entre repositórios, a execução offline, a revogação, uma descoberta persistente, uma recuperação manual com nova análise e uma única publicação Git local. Os fornecedores e o GitHub foram simulados. A aprovação de teste existiu apenas no executável de testes. A execução real do serviço exige uma prova de segurança admissível e independente.

O [ensaio Ubuntu de 554a641](https://github.com/croquete1/ApolloOffice/actions/runs/52057520492) produziu uma segunda imagem `sha256:9b8a3a3ff6e99d545db0d8478f414276d9b2e9d4c56fc4467584f2db74ec0e53`. O [arquivo de 62 ficheiros](https://github.com/croquete1/ApolloOffice/actions/runs/52057520492/artifacts/17959626814) tem SHA-256 `644895943d201932531d3ea66544e9d7ece696692fe401375f967531ff88c049`. A releitura confirmou os mesmos grafos, os zero alertas do Trivy e as nove altas independentes. Usou as mesmas versões das duas bases de dados. A compilação foi independente. A repetição da análise sobre essas bases não mede a evolução dos avisos.

O teste seguinte falhou ao tentar apagar `/usr/local/bin/fnm` com o utilizador 65532. O [ensaio de recuperação](../quality/worker_build_failure_acceptance.py) usa agora uma cópia de referência só de leitura e um diretório vazio temporário montado no mesmo destino. Exige o mesmo utilizador, a ausência inicial de qualquer `fnm` no PATH, a instalação do mesmo binário e a versão esperada. A secção de instalação é extraída da receita. Os cinco cenários correram sem rede externa ou reutilização em cache dos passos. A imagem de serviço mantém as suas permissões.

O [CI de 414e7b2](https://github.com/croquete1/ApolloOffice/actions/runs/52071175499) confirmou os cinco cenários e o ciclo Docker em Ubuntu. A imagem `sha256:b6e77cb26b20999f258b69be8bfc342ca3d90aaf4b5fdf1aad0d750674ba7668` foi analisada com a base Trivy de 27/12 às 07h16m26 UTC e o arquivo OSV das 07h49m05 UTC. O [relatório de 62 ficheiros](https://github.com/croquete1/ApolloOffice/actions/runs/52071175499/artifacts/17966661019) tem SHA-256 `19a0ad87881141c4bb56533243a214366c6319f3e173f5536a18575e846c368c`. A releitura verificou os grafos e os resultados das duas análises. Em comparação com a recolha local das 07h46 UTC, coincidiram os nomes e versões dos pacotes, as 86 correspondências e os 55 registos CVE. Trivy continuou a zero e a análise independente manteve nove altas. O êxito do ensaio com fnm permite testar a imagem. A autorização de distribuição continua bloqueada.

O [CI de d26bd22](https://github.com/croquete1/ApolloOffice/actions/runs/52106567947) concluiu a recolha conjunta dos registos CVE, o ciclo Docker e o transporte SSH em Ubuntu. A imagem `sha256:be31230991ac991fd71689e6e27253ac579631233f5b251091ed44bc8c55f95c` usou a base Trivy das 13h24m06 UTC e o arquivo OSV das 13h49m24 UTC de 27/12. O [artefacto de 62 ficheiros](https://github.com/croquete1/ApolloOffice/actions/runs/52106567947/artifacts/17983976406) tem SHA-256 `6d55cd13f9e04aa84fec1a1ffa3d61e30e4c21d5d957c7c0a3b9f5a3fb654fed`. A releitura confirmou os grafos e os resultados das duas análises. Os dados de origem são mais recentes do que na recolha local das 13h44 UTC. Coincidiram os nomes e versões dos pacotes, as 86 correspondências e os 55 registos CVE. A análise Trivy manteve zero alertas. As nove altas independentes continuam a impedir a assinatura.

O [CI de 7d82cf4](https://github.com/croquete1/ApolloOffice/actions/runs/52132985135) terminou em 27/12 às 18h14 UTC. O [artefacto de 62 ficheiros](https://github.com/croquete1/ApolloOffice/actions/runs/52132985135/artifacts/17992975839) tem SHA-256 `8402af6e883b7e3d5108f1ef6319288bd51a540759c1a803bc5d0a0580c8d5e8`. A imagem `sha256:8b8ecd5b74a5191d75814cf338c4460ee85c9f3d88e69ab49a02900d2d3a53c7` usou a base Trivy das 13h24m06 UTC e o arquivo OSV das 13h49m24 UTC. A comparação com a recolha local das 13h44 UTC detetou a atualização de `ncurses`, `ncurses-dev` e `ncurses-terminfo-base` de `6.6.20261219-r0` para `6.6.20261226-r0`. A releitura confirmou os 361 pacotes Wolfi, 2 Debian, 169 Node e 10 Go, além dos grafos incorporados. Mantiveram-se as 86 correspondências, 55 registos CVE, zero alertas Trivy e nove altas independentes. As imagens têm identidades distintas e nenhuma das duas decisões permite assinar.

O controlo de distribuição de 27/12 às 13h44 UTC terminou com código 1. O arquivo OSV de 27/12 às 13h34m18 UTC contém 402 733 entradas. Foram registadas 86 correspondências, 55 CVE, nove altas, zero críticas e zero por classificar. Os nove identificadores mantêm-se na tabela de intervenções abaixo. O relatório indica `worker_security_passed=false`. Em ambos os sistemas, `worker-manifest` recusou o relatório real sem emitir texto para assinatura. O mesmo comando aceitou o controlo positivo sintético. Não assinar esta imagem.

A recolha local manteve a base Trivy das 07h16m26 UTC. Usou RustSec das 12h38m24 UTC e os registos [CVEProject de d3bf020](https://github.com/CVEProject/cvelistV5/tree/d3bf02005cb51ea3ecb0506fe28543fe85c382d1) com data das 13h30m44 UTC. O arquivo tinha 818 698 657 bytes e SHA-256 `f9c4cd123d4715291888fabaab4bd3d4157191a5a6d92062655e4d6f6eadb3ad`. Face à decisão das 12h05 UTC (`322b70cd8877a589072a608f8cab246b616b6c0df02870fbc16106554a18fdec`), a atualização do OSV preservou todas as correspondências e os 55 registos CVE eram idênticos byte a byte. A releitura offline reproduziu a decisão. Às 13h38 UTC, o índice assinado continuava a indicar as mesmas versões nos cinco grupos de pacotes.

Na consulta de 27/12 ao índice x86_64 do fornecedor, só estavam disponíveis Expat 2.11.0-r0, SQLite 3.55.0-r0 e Xvfb 26.1.0-r0 nas linhas usadas. O pacote de desenvolvimento de ICU continuava em 79.1-r3. A declaração [CVE-2026-137326](https://www.cve.org/CVERecord?id=CVE-2026-137326) abrange até 79.1 inclusive. As bibliotecas 77 e 78 também não fornecem a ABI 79 exigida pelos consumidores.

A [consulta independente](../quality/worker_advisories.py) de 27/12 às 19h53 UTC confirmou a mesma recusa com os inventários da imagem verificados novamente e o arquivo OSV das 19h48m50 UTC, SHA-256 `48a1dc205d9b9a4344c13a668d8e4e8d573baf97e09241d29349a7f7a8b6a83a`. Usou [os registos CVE desta revisão](https://github.com/CVEProject/cvelistV5/commit/eb421043827ba0d7d5a4d79ee4088dff5c73482b). Coincidiram os 55 registos byte a byte e as 86 correspondências com a captura das 13h44 UTC. A repetição sem rede confirmou o relatório `d0dcff312d8b3d1e6718b9fd63e51dce9b644b2324460f3b4febdb4a356d4ab7` quanto ao inventário e às classificações. Os nove alertas altos persistem. O índice assinado dos pacotes afetados continuava a oferecer as mesmas versões instaladas. Esta consulta reutilizou os resultados Trivy das 13h41 UTC, dentro da validade.

Para [CVE-2026-102010](https://security-tracker.debian.org/tracker/CVE-2026-102010), compararam-se os cabeçalhos distribuídos com a [correção do GCC](https://github.com/gcc-mirror/gcc/commit/4fcaf5b1154d9cb929c5e47b509f59a801e94a5c). A instalação de ensaio usou APK com validação do índice, sem scripts, num diretório temporário. Os pacotes `libstdc++-14-dev` 14.4.0-r2, `libstdc++-15-dev` 15.3.0-r2 e `libstdc++-dev` 16.2.0-r5 contêm o bloco original de `erase_fn_imps.hpp` uma vez e nenhuma cópia do trecho corrigido. O cabeçalho do worker contém apenas o trecho corrigido. A ausência de entradas Wolfi para as variantes 14 e 15 não constitui confirmação de correção. Mantém-se o bloqueio.

Às 09h20 UTC de 27/12, as receitas públicas de [Expat](https://github.com/wolfi-dev/os/blob/main/expat.yaml), [SQLite](https://github.com/wolfi-dev/os/blob/main/sqlite.yaml), [ICU](https://github.com/wolfi-dev/os/blob/main/icu.yaml), [GCC](https://github.com/wolfi-dev/os/blob/main/gcc.yaml) e [X.Org](https://github.com/wolfi-dev/os/blob/main/xorg-server.yaml) indicavam as mesmas versões e revisões do índice x86_64 consultado no worker. Volte a consultar o índice autenticado antes de reconstruir. As receitas no ramo principal podem mudar.

| Objeto de 27/12 | SHA-256 |
| --- | --- |
| Dockerfile com LF | `9ba720f1755ef122370e78f5b2162d1171ac8bde8c5e550f53a423bec249d4ae` |
| Receita enviada com os seis ficheiros | `8fc8992a325b081d1435b12e8a078ccd707f832ac4d98697f8615910d891435d` |
| Imagem local | `cdd8da2212880708df97cef9f8cca71e0613564441612b3c798b3e9f7635a9c6` |
| Configuração linux/amd64 | `76fadedfb4c38bdb037d225d3e0206657a3f692aa82f7004c2326dcc6fb4eba2` |
| Arquivo Docker | `9945033b62d12c8b0e45fe383f8b7826648aeef23c48517b3589a0a808d47e53` |
| Análise da imagem | `27b01dde779c34efc86caeea5e88e0d3fe089826bcfaafda12b1030d5562dc31` |
| Análise do XDo | `53524c310d3515067c6aa8efc43d5d487dc03287316ffc51e301c538f1a65b71` |
| Resultado Trivy verificado | `28ca485ac3e881f94b3d12f777f665a609cf01cf716d7c3e89402fb2545eebe5` |
| Inventário das camadas | `aa7268e914a746611b0dad00c9b9eb1910a4cbe498dcce959d3568cb778d297e` |
| Grafos Rust | `a1634f31d271f781366fae7674571d086db0e785c3c236c44651840a1da7b343` |
| OSV Wolfi | `b43e00d42193d84b637507718bfb418a007f88db4e5912c9c19cbb09e5520351` |
| Relatório independente | `e2f9a22c8b348811a06573aa3162e0142e1a2558ccbcb47c66793635ef6814b2` |
| Decisão local de recusa | `6a445d1406ae151f9c595763290d74c1c8af2747a75f90a5094cae10cfb2c916` |

### Verificação de bases alternativas em 27/12/2026

A [cobertura oficial do Trivy](https://trivy.dev/docs/latest/coverage/os/) inclui Azure Linux 3, SLE 15 e Photon 4. A [receita oficial de Git em Azure Linux 3](https://github.com/microsoft/azurelinux/blob/3.0/SPECS/git/git.spec) exige `openssh-clients` e fornece `git-core` no mesmo pacote. O worker proíbe o cliente SSH.

| Imagem oficial Linux amd64 | Controlo positivo | Motivo de exclusão |
| --- | --- | --- |
| [SLE BCI 15 SP7 Base](https://www.suse.com/products/base-container-images/) `sha256:c6e61ec4c844d259ac5a9fabf14233cafa86da36910f27083689ae4d8745c068` | Com o catálogo público SLE_BCI atualizado, `zypper` resolveu Git, Python e pkg-config. A simulação de `git-core` instalaria seis pacotes sem SSH. | A procura por ficheiro e a resolução conjunta de Git, `/usr/bin/Xvfb` e `/usr/bin/xauth` não encontraram os dois componentes gráficos. A simulação terminou com código 104. |
| [Photon OS 4.0](https://github.com/vmware/photon/tree/4.0) `sha256:2f5d414f089024e6a79ac5c832ce6b8ea28fd618fc812e4af7b86bc548957a6e` | Nos catálogos release, updates e extras, `tdnf provides` encontrou os caminhos de Git e Python. | Sem fornecedor para Xvfb, xauth, xvfb-run ou Xwayland. A lista de ficheiros de `xorg-applications` só incluiu utilitários de fontes e os manuais. |

A consulta abrangeu os catálogos públicos configurados nas imagens. Não houve compilação nem varredura de uma imagem completa nestas bases. Reavaliar se surgirem pacotes cobertos que preservem os comandos, a ABI e os controlos independentes.

### Ensaio gráfico em openSUSE em 27/12/2026

As [imagens de base oficiais](https://en.opensuse.org/Portal%3AContainer/Base_Container) para `linux/amd64` foram fixadas por digest. O Zypper validou a assinatura dos catálogos públicos por HTTPS. Em ambas as bases, `rpmkeys -K` confirmou os pacotes individuais de Expat, SQLite, desenvolvimento de ICU e libstdc++, Xvfb, Xwayland, Weston e as duas bibliotecas de Weston. Na resolução sem pacotes recomendados, o conjunto com Git, Python, pkg-config, Xvfb, Xauth e xvfb-run não exigiu OpenSSH.

| Base | Simulação de instalação desse conjunto | Xvfb e Xwayland no catálogo |
| --- | --- | --- |
| Tumbleweed 20261225 `sha256:5bae378f9e670e5ec9c16fd505a26dea5b77440ce27e6635c96583cb3ec406f4` | 153 pacotes adicionais | 21.1.26-1.1 e 26.1.0-1.1 |
| Leap 16.1 `sha256:2fb965f79687b348146961f9d7c57ed711d114ae314bd1f09a1e81ba75092bb0` | 157 pacotes adicionais | 21.1.21-160100.3.1 e 24.1.9-160100.3.1 |

Os históricos dos pacotes Xvfb referem a correção de CVE-2023-5574 na versão 21.1.9. O [aviso do projeto X.Org](https://openwall.com/lists/oss-security/2023/10/25/1) indica que essa versão não corrigiu o problema e identifica a configuração de vários ecrãs de protocolo do Xvfb. O [estado geral da SUSE](https://www.suse.com/security/cve/CVE-2023-5574.html) não prova a correção nestes binários. A resolução dos pacotes também não comprova a ausência das restantes altas. Por exemplo, as fichas SUSE de [CVE-2026-141595](https://www.suse.com/security/cve/CVE-2026-141595.html) e [CVE-2026-154165](https://www.suse.com/security/cve/CVE-2026-154165.html) indicavam tratamento pendente.

Em Tumbleweed, um contentor de ensaio separado executou [Xwayland](https://manpages.opensuse.org/Tumbleweed/xwayland/Xwayland.1.en.html) e [Weston](https://wayland.pages.freedesktop.org/weston/toc/running-weston.html) 16.0.2 sem rede, sem capacidades Linux, com raiz só de leitura e UID 65532. Foi preciso fixar as dimensões também no compositor para obter 1024 × 768. O cliente sem autorização foi recusado. O programa C da receita confirmou XInput2, XRender, XTest, XRecord e XKB. O GLX usou o renderizador por software. O segundo programa C falhou com a ABI 4 do XDo da distribuição e passou ao carregar a biblioteca Debian de ABI 3 da imagem atual, de SHA-256 `24f78cafbd38a06bb68e179df88aaeebf7b0576c1c449f98e75148575b741242`. Ambos os programas foram compilados no worker. O protótipo final tem ID local `sha256:28b279ef3575c478176ede5484acbd741cb5c4efc080c18c98c4d1a4cd702148`.

O protótipo não fornece os comandos `Xvfb` e `xvfb-run`. Houve avisos sobre o diretório do socket e o mapa de teclado. A [matriz do Trivy](https://trivy.dev/docs/latest/coverage/os/) lista Leap 42 e 15 e Tumbleweed. A [cobertura SUSE](https://trivy.dev/docs/latest/coverage/os/suse/) não inclui alertas sem correção. A alternativa exige compatibilidade comprovada dos comandos e uma fonte independente completa antes de considerar a troca. O ensaio não compilou nem validou um worker completo nestas bases. A receita de produção e os requisitos de autorização mantêm-se.

### Verificação da base Alpine em 27/12/2026

Às 13h06 UTC, a consulta dos seis catálogos [Alpine secdb](https://secdb.alpinelinux.org/) de `main` e `community` para 3.24, 3.25 e edge encontrou, entre os nove avisos altos, uma única referência a correção. Os três catálogos `community` atribuem CVE-2023-5574 a `xorg-server 21.1.9-r0`. O [aviso do X.Org](https://www.mail-archive.com/xorg%40lists.x.org/msg07575.html) exclui essa correção da publicação. O Debian ainda [assinala a 21.1.26](https://security-tracker.debian.org/tracker/CVE-2023-5574).

As [receitas 3.25-stable](https://github.com/alpinelinux/aports/tree/92e20496b4f94c8f52c2e6747e2a93b472acf5d4) indicavam Expat 2.11.0-r0, SQLite 3.54.1-r1, ICU 78.3-r0 e GCC 15.2.0-r9. A [receita X.Org 21.1.26-r0](https://github.com/alpinelinux/aports/blob/92e20496b4f94c8f52c2e6747e2a93b472acf5d4/community/xorg-server/APKBUILD) só acrescentava `int10-stub.patch`. O silêncio do catálogo sobre as restantes oito altas não comprova uma correção nem que estas versões estejam afetadas. Não houve substituição da base nem aprovação da imagem com esta evidência.

### Consulta anterior de 27/12/2026

Analisei novamente a imagem local `sha256:7667aa9b6fffa7a52252f767ea621c4db87e15f27f6db231a765c17ae4d418eb` sem reconstrução. Configuração `sha256:966022e518c25645638eea6480620672d715ad7ae0c7ec0e2735146c501b514f` e arquivo Docker `sha256:d797b2f72e75c00785e019bb4cb7e449c5881e6dac7157236daba459572826ca`. A base do Trivy 0.77.0 de 26/12 às 19h10m49 UTC foi descarregada em 27/12 às 00h45m57 UTC. Zero alertas. A única diferença de versão no inventário APK face ao CI de 507e74d foi `libdav1d` (1.5.5-r0 local e 1.6.0-r0 no CI).

| SHA-256 | CI de 507e74d | Consulta local de 27/12 |
| --- | --- | --- |
| Relatório integral | `54cbd9e638cb82e31b91e69e120a26567bbd9b868029bbc9ee913e3f903637dc` | `2e636374a029234a7ebbb32c3ba1416a9cd5f6a91493988888910e4c7f530dc1` |
| XDo | `cb2740c52ddc35477f0bd713da4d58d4e40d07fdfec1a408617921622d936212` | `5e75a7ce9ff6627effd69802bf4d6e979ab4c497351db1ccd6500e9e8aaf4894` |
| Arquivo OSV | `29db46461c4363f8e14c0662509559d31fd6f6e3d9644fce0ff1b5395dc93c10` | `5f78e887ae587c94a0009712e974499fe4c86f433b9aa03e4ebc46154d271539` |
| Relatório independente | `539df7e4a4271cfb93fcc67771dcfae4655a99598bad14b8108533f6c7b1a2db` | `46d83fffa5024a6f2bd45e72f00c3a8d6d6d81061e0fe32c35f2f5e42a5f2e95` |

A consulta local obteve o arquivo OSV de 26/12 às 19h33m58 UTC e os registos de 55 CVE. Voltou a identificar 86 avisos em aberto entre 402 733 entradas e os mesmos nove avisos altos. O índice assinado consultado no próprio dia ainda indicava Expat 2.11.0-r0, SQLite 3.55.0-r0, ICU 79.1-r3, libstdc++ 16.2.0-r5 e Xvfb 26.1.0-r0. Continuar a avaliar as bibliotecas incorporadas, os consumidores diretos e as correções disponíveis. Nenhum aviso foi dispensado.

### Evidência anterior

O [CI de da9e574](https://github.com/croquete1/ApolloOffice/actions/runs/51955190801) passou em Windows e Ubuntu. O [artefacto verificado](https://github.com/croquete1/ApolloOffice/actions/runs/51955190801/artifacts/17919172004) contém 62 ficheiros e tem SHA-256 `bfd0205d74b8b65d43a2cb428a7199dffc4fbd2f983d319458952c42a720631b`. Imagem `sha256:fa29e8095867ed248a1fa10fad5c70de55a05a090c4a1f3eef94d3007dc4242c`, configuração `sha256:860639653128b89cc839f2f8469326532ec58a696a7a31388485011dd1c31a04`, arquivo Docker `sha256:8787ea008a93541fc9e05354f8e17f54525d15b57516a51321981a2afc87032a`. A base do Trivy de 26/12/2026 às 13h10m01 UTC foi descarregada às 15h09m44 UTC. A repetição da análise dos relatórios confirmou zero alertas do Trivy, os grafos Rust de fnm e pnpm e os mesmos nove avisos altos independentes. A única diferença de versão face à captura local das 13h27 é `libdav1d` (1.5.5-r0 local, 1.6.0-r0 no CI). Os hashes da imagem e dos metadados APK diferem. SHA-256 do relatório integral `60c576e9002de750bfb8e21367291e31a003de7232706da1b1178624d16ddbae`, XDo `3505f728a781f377fbc59d14f6c9821a90b841e980460280d65bd5f37332b38a`, auditoria Rust `32288a7dc60f09a155b211238d42ac9b3d9b2709182f63d707dcc1b847cc3273`, comparação independente `2409d7f3a5b022cc275d4b102c6d8d27213a93fa18884909ad6cc281ffbb8467` e arquivo OSV `29db46461c4363f8e14c0662509559d31fd6f6e3d9644fce0ff1b5395dc93c10`.

O [CI de 7e32f0d](https://github.com/croquete1/ApolloOffice/actions/runs/51941684651) passou em Windows. Em Ubuntu, o Trivy registou zero críticas e altas. A consulta do nono CVE devolveu HTTP 503 e impediu a conclusão. Os 12 ficheiros do [artefacto parcial](https://github.com/croquete1/ApolloOffice/actions/runs/51941684651/artifacts/17909428988) foram verificados, incluindo os oito CVE disponíveis. A leitura local integral do inventário desse artefacto com os dados obtidos novamente às 11h54 UTC coincidiu com a leitura local anterior em 55 CVE, nove altos e zero críticos. O CI desse SHA continua reprovado.

O SHA-256 do arquivo parcial é `3590417a169e46184a4323540a877f5cf62083c6969b0443f4e767346f42e577`. A leitura independente foi repetida localmente com o inventário de `sha256:2d1b9da81a618bea75099f2185a3e476d3939dacaf8a3591af17ba16c7932b58` e um novo download de Wolfi. O arquivo OSV de 07h49 UTC tem SHA-256 `22e4ed3f45404cfe289106986b8e62225120eed9b1844d2f3b4c1f73d727ba09`. Conferidos os hashes dos registos, os 86 avisos abertos e a lista dos que exigem revisão.

No modo de arquivo local, a consulta em série espera um segundo entre registos CVE distintos. A releitura local não contacta a fonte. As leituras HTTPS de OSV e CVE admitem até duas repetições para 429, 502, 503 e 504 no mesmo destino, antes de consumir o corpo. Uma resposta 429 sem `Retry-After` interrompe a recolha. As esperas mínimas são de um e dois segundos. Uma indicação [Retry-After](https://www.rfc-editor.org/rfc/rfc9110.html#section-10.2.3) acima de 30 segundos, ambígua ou inválida encerra a tentativa. Sem redirecionamentos ou proxy herdado. Falhas de certificado, identidade, integridade ou formato impedem o relatório. Os registos são validados antes de serem guardados e confirmados por leitura posterior.

## Dependências incorporadas

O Trivy e a auditoria do `Cargo.lock` do serviço têm coberturas diferentes. A receita `2026.12.27.2` inclui controlos adicionais sobre os executáveis efetivamente instalados. Os arquivos de código e os ficheiros aplicados às ferramentas modificadas têm hashes fixados na receita. As compilações das ferramentas modificadas e as regressões sobre os binários instalados correm sem rede.

### Cargo e cópias nativas

O Cargo distribuído com a toolchain 1.100.1 continha uma cópia de SQLite 3.53.2 com FTS5. O pacote alternativo Rust de Wolfi também continha SQLite. O [código do Cargo](https://github.com/rust-lang/cargo/commit/3acc79c0c841844675bc53a605922dbfc441e750) é agora recompilado a partir do arquivo com hash fixado, com [alterações locais](../src/worker/cargo.patch) e [dependências fixadas](../src/worker/cargo.lock). O binário identifica a compilação Apollo Office. Usa as bibliotecas do sistema para SQLite e curl. A revisão preserva o cliente Git e verifica os testes de cache, metadados, compilação offline e submódulos.

A auditoria do ficheiro de dependências original assinalou 16 vulnerabilidades e 20 avisos, incluindo dependências de desenvolvimento. Na primeira reconstrução, a auditoria RustSec passou. O Trivy de 27/12 às 01h17 UTC encontrou uma alta no executável da imagem `sha256:dbf09eb90bf4440f326f3ff0203fa33f17de10a267f502ccbc0cf96adf231190`. A versão 0.85.0 de gix estava abrangida pelo [GHSA-q54r-jf2p-rfr2](https://github.com/advisories/GHSA-q54r-jf2p-rfr2). O relatório ficou preservado e a aprovação bloqueada.

A nova receita adapta as [alterações de compatibilidade do Cargo](https://github.com/rust-lang/cargo/commit/03f7f2adf32dadc9a2db02cf4dc744a5f334c735) à versão 1.100.1, usa gix 0.91.0, gix-transport 0.63.0 e faster-hex 2.2.0 do registo. A abertura de repositórios para transferência exige confiança verificada. Os erros de TLS mantêm o diagnóstico original, sem sugerir a troca de transporte. A auditoria RustSec passou nas 524 dependências do novo ficheiro. Passaram 189 testes da biblioteca, 12 de cargo-util e 245 de integração selecionados. Ficaram 31 ignorados pelas regras originais e 4 141 fora da seleção. O ensaio de rede isolada usou resolução de nomes por ficheiro e recusa local da ligação do submódulo. A validação da imagem exige a leitura do grafo incorporado no binário final, em conjunto com os de fnm e pnpm.

A [inspeção nativa](../quality/worker_native.py) percorre as camadas que alimentam o Trivy e verifica também a cópia visível dos ficheiros críticos no contentor parado. Procura bibliotecas incorporadas, versões e ligações de SQLite, ICU, Expat e Xvfb, o cabeçalho de libstdc++ e permissões da toolchain. A imagem final tem uma camada de conteúdo e admite a camada vazia identificada de `WORKDIR`. O [frontend do Dockerfile](https://docs.docker.com/reference/dockerfile/#copy---exclude) está fixado por digest. A montagem de `/dev` pertence ao motor. A cópia final omite os cinco nós de dispositivo da base. A análise percorre a imagem distribuída inteira. O utilizador predefinido é 65532:65532 e os ficheiros da toolchain são protegidos contra escrita pelo worker.

### Node e bibliotecas nativas

O Node 24.24.0 oficial incorporava SQLite 3.54.1 com FTS5 e ICU 78.3. A atualização dos pacotes de sistema deixava as duas cópias intactas. A receita recompila o [Node](https://nodejs.org/dist/v24.24.0/) com o mesmo código SQLite 3.55.0 corrigido que alimenta a biblioteca do worker e com a [correção de ICU](https://github.com/unicode-org/icu/commit/589ae9b8ee24409c0658d46c892830c5c2c89c52) aplicada na origem. Mantém ICU completo e confronta os hashes das fontes com a receita.

No binário local linux/amd64, o teste confirmou PIE, RELRO, ligação imediata, a versão e o identificador completo de `sqlite_source_id()`, as 12 opções SQLite exigidas, uma pesquisa FTS5, formatação em português e segmentação de grafemas. O passo de compilação demorou 6 230 segundos com quatro tarefas. O compilador registou avisos de API obsoleta no V8. A preparação antecipada do alvo `nodebuild` permite aproveitar o resultado no mesmo motor durante a construção da imagem. Reservar tempo e espaço para uma compilação de raiz antes da manutenção.

### fnm e pnpm

- A auditoria do ficheiro de dependências original do [fnm 1.39.0](https://github.com/Schniz/fnm/releases/tag/v1.39.0) encontrou 43 vulnerabilidades e 20 avisos. A [adaptação local](../src/worker/fnm.patch) elimina a dependência de [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543.html), usa aleatoriedade do sistema para individualizar nomes e restringe a extração ZIP. Os 30 testes do fornecedor passaram em ambiente descartável, seis dos quais precisaram de acesso ao arquivo público do Node. O perfil privado não faz essas transferências.
- O ficheiro de dependências completo do [pnpm 12.30.1](https://github.com/pnpm/pnpm/tree/10cf4b1edaee08df8578e4fe84a60e9a42dfcd12) tinha quatro vulnerabilidades e dois avisos de manutenção. O do [pnpm 12.31.0](https://github.com/pnpm/pnpm/tree/ba4752a02a0f2d7a7f28dc3faa09b410ba2706ad) ainda tem três e dois, incluindo `chrono`. Uma parte pertence ao servidor e a ferramentas auxiliares ausentes do cliente. No cliente, a [adaptação](../src/worker/pnpm.patch) atualiza a biblioteca de validação de notas assinadas para o [código da Cloudflare](https://github.com/cloudflare/azul/tree/94329fb93ca7cee167a7e58d067b634b764b7269/crates/signed_note) e evita a versão de [curve25519-dalek afetada](https://rustsec.org/advisories/RUSTSEC-2026-0620.html). O commit desta biblioteca está fixado por identificador e hash de arquivo, mas não tinha assinatura verificada. Exigir revisão da proveniência antes da distribuição.
- O cliente liga à biblioteca de sistema `libsqlite3.so.0` corrigida. Os dois módulos de registo de versões e transparência passaram 116 testes. O instalador mantém os scripts npm desativados e liga os quatro comandos ao mesmo executável nativo verificado. Os lançadores provisórios do pacote exigiam uma shell e falharam no arranque direto por Python. A compilação agora verifica também este arranque sem privilégios.
- Num ensaio isolado, `npm audit signatures` validou 13 assinaturas e 8 atestações de pacotes, com zero vulnerabilidades reportadas, em x64 e arm64. O segundo ensaio usou emulação. Essa verificação cobre os pacotes publicados. O cliente recompilado requer validação própria e assinatura da imagem final.

A [verificação dos executáveis](../quality/worker_rust_binaries.py) lê a secção `.dep-v0` de [cargo-auditable](https://github.com/rust-secure-code/cargo-auditable), confirma arquitetura, identidade, versões, fecho das dependências e relações entre pacotes. Confronta o grafo de execução com o Trivy e audita também as dependências de compilação registadas no binário. O resultado inclui as versões e os hashes dos executáveis. A auditoria exige zero avisos e zero vulnerabilidades, sem isenções. Guardar os relatórios juntamente com a evidência de origem e da compilação.

### Captura local de 26/12/2026 após a recompilação

Trivy 0.77.0, base de 07h15m28 UTC transferida às 13h27m20 UTC. A imagem linux/amd64 e o inventário Debian de XDo tiveram zero alertas altos ou críticos. Foram observados 361 pacotes Wolfi, 169 componentes Node, 10 executáveis Go e dois pacotes Debian. O Trivy reconheceu 224 componentes de execução do fnm e 590 do pnpm, com 461 e 2 607 relações confirmadas. O RustSec verificou 259 e 651 componentes, respetivamente, sem alertas. A auditoria dos ficheiros de dependências do serviço, fnm e cargo-auditable passou com 271, 335 e 48 entradas.

A consulta independente usou o arquivo de 07h49m01 UTC e 55 registos CVE obtidos de novo. Os 402 733 avisos deram 86 correspondências abertas. Confirmaram-se zero CVE críticas e nove altas. Correspondências, pontuações e hashes dos registos coincidem com a [captura anterior](#captura-de-referência-anterior-à-recompilação-de-node-fnm-e-pnpm). Mantêm-se as condições de fecho da tabela, incluindo a revisão da mitigação do Xvfb. A aprovação de produção continua bloqueada.

| Objeto | SHA-256 |
| --- | --- |
| Dockerfile com LF | `a35ed0ef57fd95a8a9d305c7049a2e2c2aea1df0dbe037803357feb4f8adaf35` |
| Receita enviada por stdin | `a4d34ed2b79efb3c8de6746b127855cd7afb65233efba445ffd4488b7694957e` |
| Imagem local | `7667aa9b6fffa7a52252f767ea621c4db87e15f27f6db231a765c17ae4d418eb` |
| Configuração | `966022e518c25645638eea6480620672d715ad7ae0c7ec0e2735146c501b514f` |
| Arquivo Docker | `56f7be95f442257bcc708a7d9293549ddd897d0f150430762b1369e62192789e` |
| Inventário APK e camadas | `fb5d8edc07e919bf2efd16188ea51a37fbedf503cf556c48c1196981c7b95f92` |
| Trivy integral | `5224352169e9891e44ce18396e9c1c61b194585fe9968b62aa6be22cfafca822` |
| Trivy XDo | `d9958f0108a7e4b6edec46d70bd7a04b8e511235a84105a30549e6b4db6a9245` |
| RustSec e grafos | `a9858d6a2fe1607ac4a966b6532b3fe5a3a332a1aec6ab81c86c4d75e354c342` |
| Resultado verificado | `0ae498c8bbc5328b6eed3083108744fc1776f0e48d093a62cb8684fa760c5b76` |
| Arquivo OSV | `22e4ed3f45404cfe289106986b8e62225120eed9b1844d2f3b4c1f73d727ba09` |
| Comparação independente | `de045ced71abc87db18db9c588cbd38db20acd6d4c40e35dc9a2b7c865d64592` |

## Execução sem rede

O [perfil privado](instalacoes-privadas.md#worker-privado-por-autorização) verifica a configuração efetiva antes de cada execução. No ensaio em Docker Desktop, o isolamento entre repositórios de níveis de confiança diferentes persistiu após reinício. O serviço recusou uma segunda ligação ao volume e uma autorização revogada. O ensaio confirmou os limites reais em cgroup v2, compilou em C e Rust e executou Node, npm, pnpm e um cliente XDo em Xvfb com UID 65532. O ensaio de ficheiros MCP confirmou a recusa de ligações simbólicas e rígidas, a preservação da permissão de execução e a recusa de escrita após revogação.

## Execução privada do Trivy

Em Linux o scanner usa o UID e GID do utilizador que guardou a imagem. Exige diretório privado, arquivo regular do utilizador sem outras ligações e cache nova com modo 0700. O arquivo fica com modo 0400 e montagem só de leitura. Em Windows a cache fica num volume dedicado descartável. Nas duas plataformas só a atualização da base do scanner usa a rede. As leituras mantêm a rede desligada, todas as capacidades removidas e a elevação de privilégios bloqueada.

No ensaio de 26/12/2026 com volume Linux, UID 0 sem capacidades obteve recusa no controlo de leitura. UID e GID 1000 conseguiram ler o arquivo de teste. A leitura completa com o mesmo utilizador, arquivo da imagem com modo 0400 e cache privada confirmou os inventários abaixo e zero alertas. A base permaneceu idêntica entre leituras. O [CI da revisão 60fab9b](https://github.com/croquete1/ApolloOffice/actions/runs/51903223421) confirmou também a montagem no runner Ubuntu.

## Captura de CI em 26/12/2026

O [CI de f3e9fea](https://github.com/croquete1/ApolloOffice/actions/runs/51932896468) repetiu a análise no [artefacto verificado](https://github.com/croquete1/ApolloOffice/actions/runs/51932896468/artifacts/17907485373). Imagem `sha256:ba4c9bba5b8d1e81c8f3a4ad92b7da39115dbc41a43b836a38fe4e791707d43e`, configuração `sha256:977eb920446306af678c4b0debc28f221738b1f4c193fd2dc455051a546ddabb`, arquivo `sha256:fa9d75127478c7a07e143d8430416ee8e0146655de7f09f1943e1a8abd709720`. A versão da base Trivy, os componentes e versões e o inventário de avisos coincidiram com a captura local. Os hashes da imagem e dos metadados APK diferem. Zero alertas Trivy, nove avisos altos independentes. SHA-256 do relatório integral `811647de790be065ab97af9118d3a75d4cffabe337533267cd417b5c4bf10a59`, XDo `1491423842e4715bd00a9fcf6e840be0dd38494dd6d112308845042a737c9bb9`, comparação independente `ec8b9be8c1ac4af9d948a52c441c42b663f159087d885252528e185edf22fb72`.

O [arquivo de 60 ficheiros](https://github.com/croquete1/ApolloOffice/actions/runs/51903223421/artifacts/17895486571) do SHA `60fab9bde28d2af5da51394679ffb733f039a3f6` foi conferido pelo SHA-256 `83a4fe7ff4b5e48dc5e650ddf6f7193912cf20a69722be22a139fbb817ab5425`. O Trivy 0.77.0 usou a base de 26/12 às 01h21 UTC e não detetou alertas. A comparação por componente e versão com a imagem local coincidiu, incluindo XDo. O inventário independente também coincidiu nas 86 correspondências e nos nove avisos altos. Os identificadores de imagem e de configuração diferem entre os ambientes. A concordância de inventários não demonstra uma construção reprodutível.

| Objeto de CI | SHA-256 |
| --- | --- |
| Imagem | `7618c75289165562c51c75bf64a19d2d7dc06100d12db6616291c2c2934f7743` |
| Configuração | `144a1209f06b495a6c01d3bad81177a31ad8478db068617bfb94a99ffe1a3996` |
| Relatório integral | `1737dfc8c88d7b53534946d9c46f2c584bf31edc760c72058dcd9c2e86ace131` |
| Relatório XDo | `6dbde4adab5d6ec4cfdeb87f6e8ec456dff888b5fb3e886fcea035ae53d07501` |
| Comparação independente | `13b72dd66d51357bc8ffb6457a1141fadb89a05118a2ad55f51099f804a9923e` |

## Repetir a verificação

Num motor Linux descartável e sem credenciais, com Python 3.11 ou superior e a versão de Rust de [quality/rust-version.txt](../quality/rust-version.txt), usar uma pasta privada nova. A partir da raiz do projeto, em Bash, executar

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
cargo install cargo-audit --version 0.23.0 --locked --features binary-scanning
cargo audit bin --help >/dev/null
for lock in Cargo.lock src/worker/fnm.lock src/worker/auditable.lock src/worker/cargo.lock; do
    cargo audit --deny warnings --file "$lock"
done

export DOCKER_BUILDKIT=1
docker build --progress=plain --target nodebuild --output type=cacheonly \
    --file src/worker.Dockerfile src/worker
docker build --progress=plain --iidfile "$work/id" \
    --file src/worker.Dockerfile src/worker
id=$(docker image inspect --format '{{.Id}}' "$(cat "$work/id")")
python3 -I quality/worker_release_gate.py "$id" "$work/trivy"
```

O contexto da compilação direta é `src/worker`. O serviço [incorpora esses mesmos seis ficheiros](../src/sh.rs) na receita enviada por stdin. A identidade da receita inclui os conteúdos. O CI constrói pelo caminho do serviço e usa o ID observado no contentor de teste antes da substituição. Verifique a imagem exata escolhida em cada instalação pelo [procedimento local](instalacoes-privadas.md#verificar-antes-de-atualizar).

O CI e `--fresh` confirmam o ID, a cobertura e a frescura da análise antes de descarregar OSV. Recusam redirecionamentos, leituras incompletas, arquivos OSV com mais de 24 horas e registos CVE já presentes. Verificam novamente os relatórios e registos antes de guardar o inventário. Para investigar uma captura histórica, `--replay` valida a leitura do Trivy no instante original e `--offline` no verificador de avisos exige o arquivo e os registos guardados, com outro nome de saída. A utilização de um arquivo fornecido localmente fica identificada em separado. Nenhuma destas leituras históricas estabelece frescura atual.

1. Conservar, quando disponíveis, `worker-security.json` e o resultado da inspeção nativa, além de `source.json`, `inventory.json`, `rust.json`, `image.json`, `xdo.json`, `result.json`, `independent.json`, o arquivo OSV e os registos de CVE. No CI, o arquivo OSV é temporário e o inventário contém o respetivo hash e data. A retenção temporária dos relatórios no CI é de 30 dias. Guardar a evidência necessária à distribuição antes de expirar. Os hashes verificam integridade relativa à captura. A distribuição requer a assinatura independente do artefacto.
2. O scanner fixado por digest descarrega uma base nova. As análises correm sem rede, sem montar o socket do Docker no scanner e sem executar a imagem candidata. Comparam-se configuração, ordem e conteúdo das camadas, plataforma e inventário APK instalado. O payload de XDo mantém os registos Debian e uma segunda leitura dedicada. O Trivy tem de reconhecer os pacotes, o SO, as versões e as ferramentas Go, Node e Rust. Qualquer alerta alto ou crítico bloqueia, tal como cobertura inválida, base expirada ou gravidade desconhecida. Não usar exclusões, VEX ou filtros de severidade.
3. [O Trivy não cobre avisos Wolfi sem versão corrigida](https://trivy.dev/docs/latest/coverage/os/wolfi/). A consulta independente mantém as correspondências pelo pacote e pelo nome da origem, mesmo quando um subpacote poderá não ser afetado. Regista a maior pontuação CVSS publicada por CNA ou ADP no [CVE List V5](https://github.com/CVEProject/cvelistV5). A conclusão do inventário não aprova a imagem. Exigir revisão de cada correspondência, incluindo entradas sem CVE ou pontuação, validação das correções nos consumidores e resolução de todos os riscos altos e críticos. Não dispensar inspeção de componentes incorporados estaticamente, binários de terceiros ou do host.
4. Testar os trabalhos representativos antes de mudar de imagem. A base usa glibc e APK. Comandos de projeto dependentes de apt ou da disposição Debian exigem validação ou migração prévia. O Xvfb suporta um ecrã de protocolo por servidor. Substituir configurações Zaphod por servidores separados ou saídas num único ecrã e testar o projeto. Manter a versão anterior e a cópia verificada para recuperação em isolamento. Não autorizar execução de trabalho numa imagem com alertas pendentes.

## Captura de referência anterior à recompilação de Node, fnm e pnpm

No [CI de 1640176](https://github.com/croquete1/ApolloOffice/actions/runs/51895622002), a transferência de X.Org terminou com o código 28 antes da análise. O build passou a obter o arquivo 26.1.0 diretamente de [X.Org](https://xorg.freedesktop.org/archive/individual/xserver/) por HTTPS. Se a origem estiver indisponível, tenta o [espelho Alpine](https://distfiles.alpinelinux.org/distfiles/edge/). Ambos devolveram exatamente 2 890 148 bytes com o SHA-256 fixado. O build rejeita erros de certificado, redirecionamentos e falhas de integridade. O teste offline executa o mesmo bloco de shell. A reconstrução local com cache preservou o digest da configuração e o inventário instalado.

| Objeto | SHA-256 |
| --- | --- |
| Dockerfile, com LF | `d8e10cc8fedf076db90ff45eb4c7374b053f888d90c3a665a6378c6e6db5e047` |
| Imagem no motor local | `ae71d2bcb8d94e1842f632cab861bf4c3cd6f97183c9daa6a3b46efc6308f3cc` |
| Configuração linux/amd64 | `ac5a4c6ca3f8f16bb5b68db312fc08129bbfc6acbe6c0d7541ecee5c061425f4` |
| Arquivo Docker | `b62fc623fd4d5f355b57325b5b84d240db98b554a4ce263c9eb01c85993a0417` |
| Relatório integral | `2368f699ff649bd9bfede716812db7523fb4ed73370736d77b21e03c73fcd630` |
| Relatório XDo | `c48f654debcf2e620295a4ff77af2607350654778b5f68e24af2afe6a59db19a` |
| Relatório independente | `d64609730561762f72558419a3308ffcc1b46de283662a6f7842e775e9ef2123` |
| OSV Wolfi, 07h49m01 UTC | `22e4ed3f45404cfe289106986b8e62225120eed9b1844d2f3b4c1f73d727ba09` |

A base do Trivy 0.77.0 foi atualizada às 07h15m28 UTC e descarregada às 08h09m48 UTC. Foram observados 361 pacotes Wolfi, 169 componentes Node, 10 binários Go e dois pacotes Debian 13.8. Zero alertas nas quatro gravidades. O aviso do Trivy sobre SBOM de terceiros exige conferir a cobertura contra o inventário e as fontes. A distribuição anterior baseada em Debian tinha 5 críticas e 141 altas numa análise anterior. Os ecossistemas, os pacotes e as fontes de avisos diferem.

O arquivo OSV continha 402 733 entradas. Foram encontradas 86 correspondências abertas para 55 CVE distintas, nove altas e zero críticas. A imagem contém as alterações abaixo, mantendo o nome, origem e versão originais nos metadados dos pacotes, com indicação da alteração local. As nove continuam no relatório para revisão. Não inferir que uma nova compilação com dependências diferentes herda estes resultados.

| Componente e avisos | Intervenção e prova local | Condição de fecho |
| --- | --- | --- |
| Expat, CVE-2026-137992, 141595, 141596 e 154165 | Patches dos PR [1537](https://github.com/libexpat/libexpat/pull/1537), [1535](https://github.com/libexpat/libexpat/pull/1535), [1545](https://github.com/libexpat/libexpat/pull/1545) e [1575](https://github.com/libexpat/libexpat/pull/1575) com pré-requisitos verificados. Testes do projeto, API estreita e larga, símbolos e consumidores CPython. | Rever a correspondência entre versões, ABI e patches de cada consumidor. |
| SQLite, CVE-2026-154739 e 154740 | Correções [FTS5](https://github.com/sqlite/sqlite/commit/2f98790dd224128726c92a5771334d50fbab5f3a) e [dependências](https://github.com/sqlite/sqlite/commit/2e21a28e8d6f579abceae3e995797a866e83356e), incluindo a proteção de sqlite3_result_value. Passaram 7 194 testes em 16 suites, a regressão de concorrência e os testes dos consumidores instalados. | Exigir a resolução no inventário independente do worker. Manter a [prova do executável de serviço](instalacoes-privadas.md#base-de-dados-do-serviço) em separado. |
| ICU, [CVE-2026-137326](https://github.com/unicode-org/icu/commit/589ae9b8ee24409c0658d46c892830c5c2c89c52) | Correção da biblioteca comum e prova de ucnv_clone nas ligações estática e dinâmica. | Rever referências de outras cópias incorporadas. |
| libstdc++, [CVE-2026-102010](https://github.com/gcc-mirror/gcc/commit/4fcaf5b1154d9cb929c5e47b509f59a801e94a5c) | Header corrigido e regressão do GCC compilada contra o header instalado. | Recompilar e verificar artefactos consumidores. |
| Xvfb, [CVE-2023-5574](https://security-tracker.debian.org/tracker/CVE-2023-5574) | O binário rejeita ecrãs diferentes de 0 antes de reservar recursos. Testes de rejeição e de funcionamento X11, XTest, XRecord e XDo sem privilégios. | Mitigação local. Manter o bloqueio até validar a resolução e a compatibilidade das cargas. |
