# Apollo Office pronto para produção

Preparar o Apollo Office para executar trabalhos em produção com segurança e recuperar de uma instalação falhada. A [nova captura da imagem](worker-security.md) passou o Trivy integral. A validação independente e a aceitação nas instalações continuam abertas.

## Âmbito

- Disponibilizar a aplicação completa e autónoma em Windows e Linux. Cada instalação mantém o seu painel, credenciais, base de dados, fila e execução de trabalhos. Deve funcionar com a outra máquina desligada.
- Permitir que Windows e Linux processem trabalhos diferentes do mesmo repositório autorizado em simultâneo. Uma tarefa só pode ter um responsável ativo.
- Todos os repositórios do proprietário são elegíveis. Cada um fica inativo até receber autorização individual explícita. A criação de novos repositórios não lhes dá acesso automático.
- Manter o servidor privado. O Apollo Office inicia todas as ligações ao GitHub e consulta periodicamente as alterações e falhas de CI dos repositórios autorizados. O [fluxo de notificações recebidas](../README.md#report-failed-ci-runs) fica fora desta instalação.
- Permitir acesso local ao painel e acesso remoto direto pelo navegador depois de ligar a VPN privada, sem túnel SSH adicional. Exigir sessão autenticada em ambos os casos e impedir acesso direto pela Internet ou pela rede local fora da VPN.
- Bloquear completamente as contribuições externas, incluindo pedidos de forks. Ler apenas os metadados necessários para decidir a autorização. Se a origem não for verificável, bloquear antes de descarregar código, iniciar análise, executar trabalhos ou publicar respostas.
- Eliminar os alertas críticos e altos em todas as imagens usadas, com análise integral e sem supressões.
- Preservar os trabalhos existentes, confirmar a correção de chrono com RustSec e validar a imagem final e o CI no mesmo código.
- Ensaiar a instalação e a recuperação no servidor Linux dedicado já instalado na rede do proprietário. Partir da instalação existente e validar o kernel em execução, sem depender de Ubuntu Pro. Se a produção usar outro servidor, repetir aí as verificações que dependem do equipamento e da rede.
- Verificar assinatura Ed25519 com chave independente, cópia de segurança, conclusão dos trabalhos em curso, instalação e reversão antes de autorizar produção.
- Limpar artefactos temporários e preservar a evidência no [roadmap operacional](operational-roadmap.md).

## Compatibilidade dos trabalhos

O [worker privado](instalacoes-privadas.md#worker-privado-por-autorização) exige Docker local e imagem fixada, com volume independente por autorização, validação do kernel do contentor e rede desligada. Cada repositório pode definir o seu comando de CI. O [worker atual](../src/worker.Dockerfile) inclui compiladores e ferramentas gráficas. Separar imagens exige verificar os comandos reais e impedir que a [cache de resultados](../src/pipe_impl.rs) reutilize provas de outra imagem. Todas as imagens usadas terão de cumprir os mesmos critérios Trivy.

A [política de fornecedores](instalacoes-privadas.md#autorizar-modelos) exige autorização por instalação, modelo, tipo de acesso e prazo. As ferramentas MCP verificam o lote antes do primeiro efeito e a autorização durante o trabalho. A validação com contas, custos, prazos e destinos reais continua pendente.

## Adaptações aprovadas

- O [painel](../src/web.rs) verifica o Host e a origem. O [acesso remoto](../src/vpn.rs) é opcional, exige instalação privada e usa HTTPS com endereço, interface WireGuard e clientes individuais definidos pelo proprietário. Confirmar no navegador real o funcionamento com sessão válida e a recusa após expiração, revogação, origem indevida e perda da VPN.
- Para substituir a receção de falhas de CI, consultar o GitHub Actions na branch predefinida. Confirmar repositório, proprietário, autor, origem e SHA antes de obter logs. Evitar duplicações por execução e tentativa, incluindo após reinício.
- Rever a ativação por defeito na [base de dados](../src/db.rs), as importações e os restauros. Bloquear trabalhos sem autorização comprovada, incluindo pedidos antigos em fila e instruções de comentários externos.

## Plano de execução aprovado

Acompanhar a [PR #689](https://github.com/croquete1/ApolloOffice/pull/689) e a prova por SHA no [roadmap operacional](operational-roadmap.md). As cinco etapas aplicam-se a ambas as instalações.

### 1. Corrigir dependências e validar imagens

Reconciliar a PR com a main e confirmar o resultado do CI. Reproduzir a análise por imagem, versão e arquitetura. Priorizar pacotes corrigidos com suporte. Comparar alternativas com as mesmas ferramentas e base Trivy. Só separar perfis se os comandos reais continuarem a funcionar, com isolamento de volumes e cache vinculada à imagem.

A [recolha dos CVE](worker-security.md#disponibilidade-do-inventário) exige acesso HTTPS de saída à API e ao arquivo oficial do GitHub para vários registos. Confirmar a publicação, os tempos e a identidade do arquivo no relatório independente. A recolha local das 13h44 UTC de 27/12 manteve as nove altas e a recusa de assinatura em ambos os sistemas.

**Aprovação.** Exigir zero alertas críticos e altos em cada imagem sem filtros, exclusões ou VEX. Guardar o digest, o inventário, a versão e data da base Trivy e o hash do relatório. Exigir `cargo audit --deny warnings`, regressões CPython e Expat por consumidor, compatibilidade binária e compilação de projetos representativos. Confirmar o controlo independente de avisos sem correção e a [aprovação assinada da imagem](worker-security.md#aprovação-do-worker-antes-de-qualquer-trabalho-privado) em cada instalação. Testar a revogação antes de uma nova operação. Se um alerta persistir, manter a produção bloqueada e prosseguir com as etapas independentes.

### 2. Aplicar a autorização em todo o percurso

O [controlo da origem](instalacoes-privadas.md#origem-do-código) vincula o checkout privado a SHAs verificados e recusa transferências incompletas. Vincular a autorização individual aos identificadores do proprietário e do repositório. Verificar a origem antes de ler conteúdo, iniciar trabalhos ou produzir efeitos externos. Revalidar após esperas e antes da publicação. Preservar recibos de operações anteriores para evitar duplicações.

A [deteção de comandos](instalacoes-privadas.md#sugerir-comandos-para-um-repositório-privado) exige consentimento para a leitura, mesmo em pausa. Testar registo sem conteúdo, repetição após perda de resposta, origem externa, revogação a meio da consulta e sugestão válida sem alteração da fila.

Ao [gravar ou remover a ficha](instalacoes-privadas.md#alterar-ou-remover-uma-ficha-privada), rejeitar uma sessão ou geração obsoleta. Exercitar a interrupção da ligação durante a consulta, a preservação dos bloqueios de CI e a reversão da transação se as definições ou os cancelamentos não coincidirem.

Na [transferência de definições](instalacoes-privadas.md#transferir-definições-entre-instalações), confirmar que os dois serviços conservam as suas sessões, políticas e autorizações. Verificar os limites do conjunto final, o restauro em pausa e a reversão integral após falha do SQLite. Ensaiar a operação em cada sentido sobre HTTPS.

A [leitura privada das issues](instalacoes-privadas.md#consultar-uma-issue-privada) exige a mesma autorização durante a consulta, a conta aprovada em todos os comentários, o conjunto completo por ordem e a confirmação final da issue. Verificar a suspensão de quota e a substituição da reserva de Actions entre pedidos, antes de consultar outra página ou admitir um trabalho.

Na [leitura de revisões](instalacoes-privadas.md#consultar-revisões-privadas), bloquear toda a discussão perante conteúdo externo, autorização substituída, quota suspensa ou divergência entre REST e GraphQL. Verificar os três inventários e a PR final, incluindo pedidos de alteração, comentários sem revisão conhecida, rascunhos e respostas automáticas. Repetir com as contas de serviço e conferir os recibos antes de ativar efeitos reais.

Para [fechar uma PR substituída](instalacoes-privadas.md#fechar-uma-pr-substituída), repetir a seleção após a reserva partilhada. Alterar a identidade da substituta e o evento de fecho em separado. Confirmar zero escritas perante alteração ou suspensão da quota. Simular a perda da resposta após o fecho e confirmar a retoma sem repetição nem comentário tardio. Antes de ativar esta opção, verificar no repositório autorizado os campos do último evento de fecho.

Antes de [publicar comentários](instalacoes-privadas.md#publicar-um-comentário-privado), conservar o cliente que verificou a conta e a PR. Suspender a quota entre a reserva durável e o envio e exigir zero publicações. Confirmar o comentário criado por ID e provar que uma resposta perdida, alterada ou tardia não provoca reenvio. Repetir o percurso do Watcher e o fecho pelo Steward com a conta de serviço antes da ativação.

Na [integração privada](instalacoes-privadas.md#integrar-uma-pr-privada), exigir zero PUT quando a quota ou a prova local mudam durante a reserva. Confirmar um único squash do titular, o pai e a árvore aplicável. Simular perda da resposta, indisponibilidade da base de dados e retirada do projeto. Conferir a recuperação sem reenvio e repetir em dois equipamentos com uma PR de aceitação autorizada antes da ativação.

Exercitar a [validação dos resultados](../src/origin/merge/checks.rs) com páginas de 100 e 1 elementos, execuções de outra aplicação, omissão após leitura válida e perda de autorização. A troca da identidade da PR na última página das discussões tem de impedir o pedido, mesmo que o HEAD permaneça igual. Não usar autorização local para suprir a falta de aprovação independente numa branch protegida.

Na [atualização da branch](instalacoes-privadas.md#atualizar-a-branch-de-uma-pr-privada), suspender a quota entre a reserva e o pedido. Esperar zero envios. No controlo positivo, exigir um único PUT e um pedido pendente depois do HTTP 202. Perder a resposta, retirar a ficha e confirmar por dois históricos de commits, sem novo envio. Trocar a PR, a autoria ou os bytes do recibo tem de impedir a confirmação. Repetir a observação após uma escrita ignorada em SQLite.

Ao [confirmar uma entrega incerta](instalacoes-privadas.md#confirmar-uma-entrega-incerta), vincular cada pedido ao conteúdo reservado, à instalação e à intenção original. O Watcher deve confirmar uma entrega anterior após retirada do projeto sem ganhar permissão de escrita no projeto. A perda do recibo interrompe a consulta e uma falha ao guardar a confirmação exige nova prova antes da conclusão.

Antes de receber credenciais, cada [executável da conta de serviço](instalacoes-privadas.md#executáveis-da-conta-de-serviço) tem de passar a verificação do ficheiro e do caminho. Testar a recusa antes do arranque e a retoma depois de corrigir as permissões em Windows e Linux. Verificar a proveniência e as dependências no equipamento de destino.

**Aprovação.** Demonstrar que um trabalho autorizado termina e que um fork, comentário externo, transferência de propriedade, restauro sem autorização ou revogação durante a espera não inicia novos trabalhos nem publicações. Verificar também a ausência de credenciais nos workers e de acesso entre repositórios.

### 3. Consultar o GitHub apenas por saída

A [consulta de Actions](../src/actions.rs) inclui paginação, limites de pedidos e retoma persistente. O [perfil privado](instalacoes-privadas.md#deteção-e-execução) impede a receção de relatórios e vincula a base à instalação. Confere as relações de paginação, os filtros e o ID ou o nome do repositório nas duas leituras do inventário. Só avança o cursor após guardar os resultados válidos. A admissão exige a falha e a reserva atuais, a mesma ativação e a confirmação local do recibo. O ensaio com Docker percorre consulta, Guard, Vet, comparação de duplicados e execução no commit observado, com respostas GitHub e de fornecedores simuladas. O operador pode [conferir os acessos](instalacoes-privadas.md#conferir-os-acessos-ao-repositório-de-controlo) sem alterar referências. Confirmar a operação nos dois equipamentos com as credenciais de serviço e rever as restrições de escrita e as aplicações instaladas.

**Aprovação.** Uma falha autorizada gera um único registo por tentativa. Simular páginas incompletas, limite de quota, indisponibilidade, reinício e eventos repetidos. Confirmar recuperação sem perdas nem duplicações e recusa de relatórios recebidos.

### 4. Validar o painel e preparar a recuperação

O [guia de instalações](instalacoes-privadas.md#painel-local-e-https-pela-vpn) inclui o acesso local e HTTPS pela VPN. Os testes cobrem códigos de uso único, identidade do cliente, TLS e WebSocket em loopback. Em Windows e Linux, o Firefox recusou o certificado sem confiança e passou a autenticação e a perda simulada do túnel com um perfil temporário. Completar o ensaio sobre WireGuard nas duas máquinas. A [distribuição privada](distribuicao-privada.md) valida os executáveis e o serviço conserva uma cópia consistente da base, do executável e das provas assinadas. Validar a [migração das credenciais e permissões](instalacoes-privadas.md#armazenamento-e-migração) com a conta de serviço. A confirmação de um segredo exige correspondência do fornecedor e instalação, leitura privada e rejeição de chaves de substituição incompatíveis. Ensaiar a recuperação das configurações e dos cofres externos nas instalações.

Na [compilação dos dois executáveis](distribuicao-privada.md#confirmar-os-recursos-da-compilação), verificar o inventário dos recursos no perfil de distribuição. A inclusão e a remoção de ficheiros devem refletir-se no executável mesmo com cache. Conservar os resumos antes de qualquer assinatura. A repetição local de uma compilação com as mesmas ferramentas não substitui a comparação de identidade, a assinatura independente nem a instalação e recuperação com ambos os sistemas.

**Aprovação.** Confirmar acesso autorizado e recusa fora da VPN em dispositivos remotos. Rejeitar assinaturas inválidas e artefactos alterados antes de instalar. Recusar índices inconsistentes e chaves estrangeiras sem correspondência mesmo com hashes corretos. Restaurar a cópia validada e comparar integridade, permissões, fila e recibos sem repetir efeitos externos. Conferir o nome da salvaguarda e o SHA-256 do recibo com o registo externo. Ensaiar a recusa de outra cópia íntegra e a retoma com o original em cada sistema. Na transição, testar a leitura do formato antigo e exigir `--require-bound-recovery` para o instalador de formato 2.

### 5. Ensaiar no equipamento real e decidir a entrada em produção

Inventariar os dois sistemas em modo de leitura. Depois do registo de cada versão, executar `inspect-host --installed-release --sqlite-runtime` em ambas as contas finais, [conferir os comprovativos locais](instalacoes-privadas.md#verificar-os-comprovativos-locais), [comparar as duas instalações](instalacoes-privadas.md#comparar-windows-e-linux) com inventários v4 novos, o pacote original e as aprovações assinadas e testar HTTPS nas contas finais. Verificar suporte da distribuição, correções do kernel carregado, motor de contentores, isolamento e rede. Suspender novas admissões, concluir trabalhos ativos e confirmar a cópia antes da instalação de ensaio. Exercitar reinício e reversão para uma versão compatível com os dados. Se falhar, manter admissões suspensas até confirmar a recuperação.

**Aprovação.** Registar resultados por plataforma e por artefacto. Exigir a matriz de CI aplicável no SHA exato, revisão dos problemas materiais, proteções da main, CI após integração e provas no servidor. Qualquer validação obrigatória indisponível permanece pendente. A entrada em produção requer autorização própria.

## Aceitação das instalações autónomas

O [workflow antigo](../.github/workflows/release.yml) continua limitado ao repositório de origem. O [canal próprio](distribuicao-privada.md) exige Windows e Linux x64 emparelhados. A prova local usa dois pacotes de ensaio. A produção depende de versões finais autorizadas, custódia independente, acesso pelas contas de serviço e recuperação em cada máquina.

Na etapa 5, desligar a outra máquina e demonstrar em cada sistema instalação, autenticação, deteção de falhas, execução isolada, reinício, restauro e reversão. Depois ligar as duas máquinas e verificar que o mesmo evento não origina trabalhos ou publicações duplicadas.

### Coordenação pelo GitHub na etapa 3

**Decisão.** Usar um repositório privado dedicado no GitHub, excluído da automação. Guardar apenas identificadores, estados e referências de confirmação, sem credenciais, código dos projetos ou logs. Validar identidade, proprietário e visibilidade privada antes de confiar no registo. Usar permissões mínimas distintas por instalação.

**Implementação em validação.** Os bloqueios de [processo](../src/main.rs) e [SQLite](../src/db.rs) são locais. A [coordenação](../src/coordination.rs) usa criação exclusiva por tarefa e commits de pai único sobre o SHA observado, sem forçar atualizações. O [ensaio em processos separados](instalacoes-privadas.md#provas-e-limites) confirma recuperação de resposta perdida, continuidade da outra instalação e recusa de uma cópia antiga. Usa HTTPS local e respostas Git simuladas. Uma verificação separada na API de referências do GitHub confirmou uma única criação e um único avanço entre pedidos concorrentes. Concluir o ensaio com as duas instalações antes de aceitar o mecanismo.

[Confirmar a intenção](instalacoes-privadas.md#reservas-suspensão-e-recuperação) após as leituras de autorização e antes de reservar o custo ou iniciar o envio. Exigir a mesma intenção dentro da transação do custo, da reserva do comentário e dos pedidos do Steward. A perda da referência deve impedir o efeito. Verificar também uma divergência passageira e a recuperação sem duplicação. A reserva e a publicação de uma PR são pedidos distintos. Se o resultado for incerto, bloquear a repetição até reconciliar o efeito. Não reatribuir por silêncio da máquina.

As duas instalações consultam um registo comum independente de ambas por ligações de saída. Antes de iniciar um trabalho, exigir uma reserva atómica por repositório e tarefa. Se ambas detetarem a mesma falha, só a instalação que obtiver a reserva pode iniciar a correção. A outra pode tratar uma falha distinta. Serializar alterações incompatíveis à mesma branch.

Se a reserva não puder ser confirmada, suspender novos trabalhos e publicações afetados. Antes de reatribuir, impedir que a instância anterior volte a publicar e reconciliar efeitos incertos com o GitHub. Um prazo expirado, por si só, não autoriza repetir um envio.

**Aprovação.** Testar concorrência sobre a mesma falha, tarefas distintas em paralelo, perda de ligação após publicação, reinício com dados antigos e recuperação sem duplicar PRs ou comentários. Com uma máquina desligada, a outra deve continuar a aceitar tarefas livres enquanto conseguir consultar o registo comum.

## Dados pendentes para a etapa 5

- Repetir o [inventário de leitura](instalacoes-privadas.md#inventário-antes-de-iniciar-o-serviço) sob as duas contas finais. Nesta sessão só foi possível observar Windows 11 Pro 25H2 x64, revisão registada 26200.10251, Docker Desktop 29.10.2 com kernel WSL2 6.18.58.1 e, em isolamento, Debian 13 sobre o mesmo kernel. A revisão Windows observada ficou abaixo da referência de dezembro. Exigir atualização, reinício aplicável e verificação do sistema em execução.
- O servidor Linux dedicado e os clientes WireGuard ainda não estão acessíveis para o ensaio. Confirmar no servidor a distribuição e o kernel suportados, motor Docker local e imagem exata, política de rede, conta e armazenamento. Repetir o acesso remoto permitido e bloqueado, incluindo a desativação da interface e a recuperação. Conservar estes resultados separados das provas de CI e de loopback.
