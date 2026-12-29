# Aceitação local

O GitHub Actions está desativado. A aceitação de cada PR e da main depende dos estados `ci-local/linux` e `ci-local/windows`, publicados pelo executor local do proprietário. Este documento descreve o que esse executor tem de cumprir e o [programa](../quality/local_acceptance.py) que permite repetir à mão os perfis mais exigentes. O programa não publica estados nem altera proteções. A configuração do executor é privada e não pertence a este repositório.

## Cobertura exigida

O [workflow](../.github/workflows/ci.yml) continua a ser a definição única dos testes. O executor lê esse ficheiro no commit em teste e corre todas as etapas aplicáveis. A lista `COVERAGE` do programa classifica cada etapa. Uma etapa nova, retirada ou com outro nome faz falhar `test_local_acceptance.py` até ser classificada.

| Classe | Regra |
| --- | --- |
| required | Corre em Linux e Windows. |
| linux | Corre só em Linux, como no workflow. |
| conditional | Ensaio P4 A/B. Corre quando a PR é deste repositório e o título contém `[perf-acceptance]`. Nos outros casos fica registado como não aplicável, com a condição avaliada. |
| artifact | Conserva o artefacto localmente com inventário SHA-256, consulta, verificação e recuperação. A ausência de um ficheiro exigido faz falhar o teste. |
| setup, cache | Preparação. Uma cache nunca contém código deste projeto nem substitui a compilação do commit em teste. |

Uma etapa obrigatória sem suporte conta como falha. Uma condição falsa, uma falha de infraestrutura e uma falha do código têm resultados diferentes. Só um conjunto completo e com provas íntegras aprova o commit.

### Seis exclusões encontradas na PR #689

O executor aprovava o perfil Linux com a nota "6 partes de workflow não correm aqui". As seis partes eram:

| Parte excluída | Motivo | Execução atual |
| --- | --- | --- |
| Trabalho `test (windows-latest)` | O interpretador só corria trabalhos Linux e o perfil Windows não provava todas as etapas. | VM Windows sem rede: checkout exato, toolchain, Node, rustfmt, testes, build com identidade e recursos incorporados. |
| Process acceptance (seven isolated Linux suites) | O contentor não podia criar namespaces. | Namespaces reais de rede, PID e montagem na VM Linux descartável. |
| Upload Control Room visual reference | Ação de publicação sem equivalente local. | Capturas validadas e conservadas. |
| Real Docker worker lifecycle (isolated hosted runner) | O contentor não tinha Docker. | Docker e BuildKit próprios da VM descartável. |
| Real SSH worker transport (isolated loopback) | O contentor não podia criar namespaces. | Servidor SSH temporário num loopback isolado da VM. |
| Retain Docker security evidence | Ação de publicação sem equivalente local. | Relatórios Trivy, RustSec e avisos independentes conservados. |

A contagem também escondia lacunas: as etapas do workflow só corriam nas PRs que o alteravam. Nas restantes faltavam Firefox com TLS e perda de túnel, os recursos incorporados e a auditoria dos ficheiros `src/worker/*.lock`. O perfil Windows não definia o commit na compilação nem verificava a identidade.

## Identidade do executável

Antes da compilação de release, confirmar que HEAD é o SHA autorizado e que a árvore está limpa. Definir `APOLLO_OFFICE_BUILD_COMMIT` com o SHA completo, compilar com `cargo build --release --locked` e executar [check_release_identity.py](../quality/check_release_identity.py). A verificação cobre versão, plataforma, commit, tamanho e SHA-256. O perfil `process` recusa um executável de outro commit antes de iniciar os ensaios.

## Isolamento

- Os testes com Docker, sudo ou namespaces correm numa VM descartável, sem portas de entrada, sem credenciais e sem acesso à rede local ou ao Docker do computador. O disco é eliminado no fim, mesmo após cancelamento.
- Nunca ligar um socket Docker de produção nem conceder sudo a código de PR fora dessa VM.
- As credenciais usadas nos ensaios são sintéticas. O resultado da VM é tratado como dado não confiável e validado antes de ser guardado.

## Execução manual

Usar uma cópia limpa e descartável do código revisto, sem segredos, com Python 3.11 ou superior. Obter o SHA completo do pedido autorizado por um canal independente e passá-lo em `EXPECTED_SHA`. O programa verifica o HEAD e recusa alterações locais. A pasta de provas deve ser privada e externa ao checkout.

| Perfil | Ambiente e prova |
| --- | --- |
| release | Linux sem privilégios, Rust e Cargo na versão indicada em quality/rust-version.txt. Compila com o commit aprovado, verifica a identidade e os recursos incorporados. |
| process | VM Linux descartável, sudo não interativo, util-linux e iproute2. Exige o executável do perfil release para o mesmo commit. |
| chromium | Chrome ou Chromium em PATH ou CHROME_BIN. Corre o ensaio da interface e valida as capturas desktop e móvel. Usar ambiente isolado, dado que a fixture existente desativa a sandbox do navegador. |
| firefox | Linux sem privilégios, Rust, Firefox e certutil de libnss3-tools. Exige o marcador do teste TLS e perda de túnel. |
| docker | VM Linux descartável dedicada, daemon Docker local limpo, BuildKit, ferramentas Rust, acesso às fontes, imagens e bases de avisos previstas no workflow. Acesso ao socket Docker equivale a controlo da máquina. |
| ssh | VM Linux descartável, utilizador sem privilégios, sudo não interativo, OpenSSH cliente e servidor, util-linux e iproute2. Usa os namespaces e as chaves temporárias do ensaio existente. |

```sh
python3 quality/local_acceptance.py --sha "${EXPECTED_SHA:?}" --pr "${PR_NUMBER:-0}" \
  --evidence "$HOME/apollo-evidence" \
  --profile release --profile process --profile chromium --profile firefox \
  --profile docker --profile ssh --disposable-vm
```

Docker, SSH e process exigem confirmação explícita da VM descartável. O sinalizador não cria nem certifica o isolamento. Destruir a VM após guardar os resultados, sobretudo se houver cancelamento ou timeout.

O programa usa os comandos revistos do workflow. Se o ficheiro mudar, rever o diff, os blocos e a classe de cada etapa antes de atualizar o resumo SHA-256 e a lista `COVERAGE`.

## Provas

Cada execução reserva uma pasta nova. O manifesto indica repositório, PR, SHA, plataforma, arquitetura, tentativa, perfis, identidade do executável e SHA-256 de cada ficheiro. Conservar durante pelo menos 30 dias os manifestos, logs, capturas e relatórios JSON, incluindo falhas. A data `retain_until` indica o mínimo de conservação.

Verificar uma pasta antes de a aceitar:

```sh
python3 quality/local_acceptance.py --verify --evidence "$RUN_FOLDER" \
  --sha "${EXPECTED_SHA:?}" --pr "${PR_NUMBER:-0}" --profile release --profile process
```

A verificação recusa ficheiros em falta, alterados ou a mais, outro commit, outra PR, outro repositório, perfis sem PASS e executáveis de outro commit. O manifesto não tem assinatura: guardar o resumo dele fora da pasta quando a origem não for de confiança. Não substituir por este programa os testes de base, Python, Rust e Windows nem os critérios de distribuição.

### Como interpretar a verificação

O programa verifica a integridade de **todos os perfis declarados com PASS**. O argumento `--profile` indica os que têm de ter passado. A tentativa deve ser positiva, o inventário de estados deve estar completo e o workflow deve corresponder à versão revista pelo verificador. Uma pasta antiga deve ser verificada com a versão correspondente do verificador após confirmar a sua origem. Não alterar um manifesto para o fazer passar.

Nos perfis com testes Rust, o cabeçalho, os resultados individuais e o resumo devem indicar o mesmo conjunto de testes, pela ordem de execução e sem falhas nem omissões. Um marcador isolado não comprova a conclusão do ensaio.

| Perfil | Prova exigida na pasta |
| --- | --- |
| release | Registo dos dois testes de recursos incorporados e identidade completa do executável Linux. |
| process | Identidade do executável, sete grupos pela ordem prevista, cada um com saída zero e o seu recibo terminal, e o resumo final. A execução compara também as identidades antes e depois dos ensaios. |
| chromium | Registo completo pela ordem do ensaio, com repouso e atividade nas duas vistas, capturas na mesma pasta e definições a 1366 e 390 píxeis. Dois PNG válidos, de 1656 × 1146 e 390 × 844. |
| firefox e ssh | Marcador do ensaio de perda de túnel ou resultado do teste de transporte, conforme o perfil. |
| docker | Recibos dos cinco ensaios, relatórios da mesma imagem e registos locais dos CVE. A conferência é offline e preserva os avisos que exigem revisão. |

`VERIFIED` confirma a coerência da pasta. Para atribuir a prova ao executor, comparar o SHA-256 do manifesto com o valor conservado por um canal independente. Uma prova Docker íntegra pode conter alertas que impedem a distribuição do worker.
