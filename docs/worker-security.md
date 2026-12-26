# Validação da imagem do worker

O serviço Windows e o serviço Linux usam o mesmo [worker Linux](../src/worker.Dockerfile). Os testes descritos abaixo correram no Docker Desktop com Linux amd64. Cada instalação precisa de validar a sua imagem concreta, o motor, o kernel ativo, os volumes, os comandos dos projetos autorizados e a recuperação. Não há aprovação para produção.

## Disponibilidade do inventário

O [CI de 7e32f0d](https://github.com/croquete1/ApolloOffice/actions/runs/51941684651) passou em Windows. Em Ubuntu, o Trivy registou zero críticas e altas. A consulta do nono CVE devolveu HTTP 503 e impediu a conclusão. Os 12 ficheiros do [artefacto parcial](https://github.com/croquete1/ApolloOffice/actions/runs/51941684651/artifacts/17909428988) foram verificados, incluindo os oito CVE disponíveis. A leitura local integral do inventário desse artefacto com os dados obtidos novamente às 11h54 UTC coincidiu com a leitura local anterior em 55 CVE, nove altos e zero críticos. O CI desse SHA continua reprovado.

O SHA-256 do arquivo parcial é `3590417a169e46184a4323540a877f5cf62083c6969b0443f4e767346f42e577`. A leitura independente foi repetida localmente com o inventário de `sha256:2d1b9da81a618bea75099f2185a3e476d3939dacaf8a3591af17ba16c7932b58` e um novo download de Wolfi. O arquivo OSV de 07h49 UTC tem SHA-256 `22e4ed3f45404cfe289106986b8e62225120eed9b1844d2f3b4c1f73d727ba09`. Conferidos os hashes dos registos, os 86 avisos abertos e a lista dos que exigem revisão.

As leituras HTTPS de OSV e CVE admitem até duas repetições para 429, 502, 503 e 504 no mesmo destino, antes de consumir o corpo. As esperas mínimas são de um e dois segundos. Uma indicação [Retry-After](https://www.rfc-editor.org/rfc/rfc9110.html#section-10.2.3) acima de 30 segundos, ambígua ou inválida encerra a tentativa. Sem redirecionamentos ou proxy herdado. Falhas de certificado, identidade, integridade ou formato impedem o relatório. Os registos são validados antes de serem guardados e confirmados por leitura posterior.

## Dependências incorporadas

O worker ainda exige correções nas bibliotecas incorporadas no Node e no pnpm. O Trivy e a auditoria do `Cargo.lock` do Apollo Office não cobrem por si só as cópias incorporadas nessas ferramentas.

Em 26/12/2026, `process.versions`, `PRAGMA compile_options` em `node:sqlite` e a inspeção das dependências ELF do Node 24.24.0 mostraram SQLite 3.54.1 com FTS5 e ICU 78.3 incorporados. A substituição das bibliotecas de sistema por si só deixa estas cópias intactas. Validar o executável reconstruído, os formatos internacionais, o acesso SQLite e a cadeia de distribuição.

O [código do pnpm 12.30.1](https://github.com/pnpm/pnpm/tree/10cf4b1edaee08df8578e4fe84a60e9a42dfcd12) tem um `Cargo.lock` comum ao cliente, servidor e ferramentas auxiliares. A auditoria integral desse ficheiro encontrou quatro alertas de vulnerabilidade e dois de manutenção. No executável instalado há referências a `libsqlite3-sys 0.41.0`, FTS5, `crypto-bigint 0.5.5`, `curve25519-dalek 4.1.3` e `rsa 0.9.10`. Uma pesquisa de cadeias não prova o conjunto das dependências ligadas. O [código da versão 12.31.0](https://github.com/pnpm/pnpm/tree/ba4752a02a0f2d7a7f28dc3faa09b410ba2706ad) mantém três alertas de vulnerabilidade e dois de manutenção no projeto completo. Entre estes últimos está `chrono 0.4.46`. Validar a árvore de compilação efetiva e o binário distribuído, incluindo a cópia SQLite, sem isenções.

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

Num motor Linux descartável e sem credenciais, com Python 3.11 ou superior, usar uma pasta privada nova. A partir da raiz do projeto, em Bash, executar

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
docker build --progress=plain --iidfile "$work/id" - < src/worker.Dockerfile
id=$(cat "$work/id")
python3 quality/worker_security_gate.py "$id" "$work/trivy"
curl --fail --silent --show-error --proto '=https' --max-filesize 1073741824 \
  -D "$work/osv.headers" -o "$work/wolfi.zip" \
  'https://osv-vulnerabilities.storage.googleapis.com/Wolfi/all.zip'
python3 quality/worker_advisories.py "$work/trivy" "$work/wolfi.zip" \
  "$work/cves" "$work/independent.json"
```

O CI usa o ID observado no contentor de teste antes da substituição. Recusa respostas OSV redirecionadas, incompletas ou com mais de 24 horas. No procedimento manual, confirmar HTTP 200, comprimento, origem, data e frescura antes de usar o arquivo. Usar `--offline` apenas para repetir uma análise de dados arquivados, com outro nome de saída. Uma cópia histórica não certifica frescura.

1. Conservar `source.json`, `image.json`, `xdo.json`, `result.json`, `independent.json`, o arquivo OSV e os registos de CVE. A retenção temporária dos relatórios no CI é de 30 dias. Guardar a evidência necessária à distribuição antes de expirar. Os hashes verificam integridade relativa à captura. A distribuição requer a assinatura independente do artefacto.
2. O scanner fixado por digest descarrega uma base nova. As análises correm sem rede, sem montar o socket do Docker no scanner e sem executar a imagem candidata. Comparam-se configuração, ordem e conteúdo das camadas, plataforma e inventário APK instalado. O payload de XDo mantém os registos Debian e uma segunda leitura dedicada. O Trivy tem de reconhecer os pacotes, o SO, as versões e as ferramentas Go e Node. Qualquer alerta alto ou crítico bloqueia, tal como cobertura inválida, base expirada ou gravidade desconhecida. Não usar exclusões, VEX ou filtros de severidade.
3. [O Trivy não cobre avisos Wolfi sem versão corrigida](https://trivy.dev/docs/latest/coverage/os/wolfi/). A consulta independente mantém as correspondências pelo pacote e pelo nome da origem, mesmo quando um subpacote poderá não ser afetado. Regista a maior pontuação CVSS publicada por CNA ou ADP no [CVE List V5](https://github.com/CVEProject/cvelistV5). A conclusão do inventário não aprova a imagem. Exigir revisão de cada correspondência, incluindo entradas sem CVE ou pontuação, validação das correções nos consumidores e resolução de todos os riscos altos e críticos. Não dispensar inspeção de componentes incorporados estaticamente, binários de terceiros ou do host.
4. Testar os trabalhos representativos antes de mudar de imagem. A base usa glibc e APK. Comandos de projeto dependentes de apt ou da disposição Debian exigem validação ou migração prévia. O Xvfb suporta um ecrã de protocolo por servidor. Substituir configurações Zaphod por servidores separados ou saídas num único ecrã e testar o projeto. Manter a versão anterior e a cópia verificada para recuperação em isolamento. Não autorizar execução de trabalho numa imagem com alertas pendentes.

## Captura de 26 de dezembro de 2026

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
| SQLite, CVE-2026-154739 e 154740 | Correções [FTS5](https://github.com/sqlite/sqlite/commit/2f98790dd224128726c92a5771334d50fbab5f3a) e [dependências](https://github.com/sqlite/sqlite/commit/2e21a28e8d6f579abceae3e995797a866e83356e), incluindo a proteção de sqlite3_result_value. Passaram 7 194 testes em 16 suites, a regressão de concorrência e os testes dos consumidores instalados. | Verificar em separado a cópia SQLite incorporada pelo executável Rust. |
| ICU, [CVE-2026-137326](https://github.com/unicode-org/icu/commit/589ae9b8ee24409c0658d46c892830c5c2c89c52) | Correção da biblioteca comum e prova de ucnv_clone nas ligações estática e dinâmica. | Rever referências de outras cópias incorporadas. |
| libstdc++, [CVE-2026-102010](https://github.com/gcc-mirror/gcc/commit/4fcaf5b1154d9cb929c5e47b509f59a801e94a5c) | Header corrigido e regressão do GCC compilada contra o header instalado. | Recompilar e verificar artefactos consumidores. |
| Xvfb, [CVE-2023-5574](https://security-tracker.debian.org/tracker/CVE-2023-5574) | O binário rejeita ecrãs diferentes de 0 antes de reservar recursos. Testes de rejeição e de funcionamento X11, XTest, XRecord e XDo sem privilégios. | Mitigação local. Manter o bloqueio até validar a resolução e a compatibilidade das cargas. |
