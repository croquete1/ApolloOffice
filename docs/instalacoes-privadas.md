# Operar duas instalações privadas

O perfil privado exige autorização individual para cada repositório, consulta de Actions por saída e coordenação pelo GitHub. Este guia serve para ensaios isolados. A entrada em produção continua sujeita ao [plano aprovado](plano-producao-apollo.md).

## Inventário antes de iniciar o serviço

Execute o binário de confiança como a futura conta de serviço. Em Windows use `.\apollo-office.exe` e em Linux use `./apollo-office`. Pode pedir as duas verificações no mesmo comando.

```text
apollo-office inspect-host
apollo-office inspect-host --sqlite-runtime
apollo-office inspect-host --docker
apollo-office inspect-host --vpn
```

Com as opções acima, o comando escreve uma linha JSON `apollo-office.host-inventory/v1` sem abrir a base, iniciar o serviço ou consultar o GitHub. Por omissão recolhe apenas o sistema, a arquitetura nativa, a versão e se o processo está elevado em Windows ou tem UID efetivo zero em Linux. Um valor falso em `privileged` não avalia as capacidades Linux, grupos, ACL ou o poder conferido pelo motor. Em Linux regista a identificação da distribuição e o kernel em execução. Num contentor, a distribuição pode ser diferente da do anfitrião. Execute no próprio servidor.

Em Windows, confirme a revisão registada e o estado de reinício com o Windows Update. O aviso `registered_build_predates_KB5143899` identifica revisões cliente das séries 26100, 26200 e 26300 anteriores à [atualização de 11 de dezembro](https://support.microsoft.com/en-gb/servicing/os/windows-11/2026/12/kb5143899-windows-11-24h2-25h2-26h2-update). A ausência do aviso não demonstra suporte nem atualização integral do sistema.

- `--docker` consulta o [motor local](#worker-privado-por-autorização) com o cliente do serviço. Quando existe um ID configurado, verifica também a imagem contra o mesmo contrato de `verify-worker`. Sem ID, os campos `image_id` e `worker_tools` ficam nulos. Nenhum contentor é criado por esta consulta.
- `--vpn` exige a configuração privada completa. Valida a interface e as rotas e ensaia as opções do socket sem escutar na porta. Não carrega a chave privada, não avalia o certificado e não testa a firewall. O resultado inclui a contagem de pares, sem endereços.
- Uma verificação pedida e indisponível termina com erro, sem relatório parcial. As verificações não pedidas ficam nulas. O campo `production_authorized` é sempre falso. Guarde os resultados em local restrito e complete as verificações de instalação, coordenação e recuperação do plano.

### Verificar os comprovativos locais

Execute cada consulta na conta de serviço com o executável instalado, o serviço parado e o ambiente protegido. Depois do registo da versão pode verificar primeiro a instalação e, quando as restantes configurações estiverem disponíveis, verificar o conjunto. Substitua o caminho de dados pela raiz da instalação. Em Windows use `apollo-office.exe` com o caminho completo.

```text
apollo-office --data "./dados" inspect-host --installed-release --sqlite-runtime
apollo-office --data "./dados" inspect-host --installed-release --approved-worker --vpn-identity --vpn
```

As três opções novas usam o formato `apollo-office.host-inventory/v2`. Uma falha impede a emissão do relatório. Uma verificação não pedida nem implicada fica nula.

- `--installed-release` exige o registo assinado no disco, a versão e o commit do processo, o executável da plataforma e a ausência de atualização pendente. Confira o manifesto comum e o hash de cada executável com o [pacote aprovado](distribuicao-privada.md#registar-a-primeira-instalação).
- `--approved-worker` exige o ID e a [aprovação configurada](worker-security.md#assinar-e-verificar). Inclui a consulta Docker. Compara a arquitetura e as camadas observadas com as assinadas e relê a aprovação. Confira o hash e os instantes UTC em segundos Unix. Uma verificação isolada de compatibilidade continua disponível com `--docker`.
- `--vpn-identity` implica `--installed-release`. Permite carregar a chave da conta de serviço e verifica o certificado do servidor, a cadeia de confiança, o IP e a correspondência da chave. Não abre a porta HTTPS. Para incluir interface e rotas, peça também `--vpn`. Sozinha, a opção `--vpn` continua sem ler a chave.

O relatório não contém credenciais nem endereços. Guarde-o sob controlo da conta do serviço. É uma observação local, sem assinatura própria e sem garantia de continuidade. Confirme no arranque as provas de confiança e no terreno o acesso pela VPN, a recusa fora dela e a coordenação entre as duas instalações. Nenhuma combinação autoriza produção.

### Comparar Windows e Linux

Faça esta verificação com os dois serviços parados, nas respetivas contas finais. Use um verificador de confiança, o pacote emparelhado original e a chave pública `APOLLO_OFFICE_UPDATE_PUBKEY` confirmada por um canal independente. Mantenha a chave privada de assinatura fora das máquinas. Não defina `APOLLO_SIGNING_KEY_FILE`.

1. Gere um valor novo com `python -c "import secrets; print(secrets.token_hex(32))"`. Use os mesmos 64 caracteres minúsculos nas duas recolhas e na comparação. Descarte o valor depois do ensaio.
2. Em cada máquina, execute o binário instalado com `--data DADOS inspect-host --pair-challenge VALOR`. Este pedido inclui todas as verificações de instalação, SQLite, worker aprovado, identidade HTTPS e WireGuard. Exige acesso à chave HTTPS local após validar o executável. Repete a leitura do sistema e do túnel depois da consulta Docker. Não abre o painel.
3. Se o comando terminar com código zero, guarde a linha JSON em UTF-8 sem BOM. Use ficheiros novos num diretório privado, separado do pacote e dos dados. Em Linux use `umask 077` e modo 0600 ou 0400. Em Windows use um diretório privado criado com `init-storage` e conserve as ACL herdadas. Evite redirecionamentos que convertam a saída para UTF-16. Confira os hashes dos ficheiros nas máquinas de origem e no verificador após a transferência por canal autenticado. Repita este cuidado para as aprovações assinadas de cada worker.
4. Num dos sistemas de confiança, substitua os parâmetros abaixo pelos caminhos absolutos locais. Confirme a versão e os 40 caracteres do commit por um canal independente. Em Windows use o executável correspondente.

```text
apollo-office compare-installations --pair-challenge VALOR --directory PACOTE --version VERSAO --source-commit COMMIT --windows-inventory RELATORIO_WINDOWS --linux-inventory RELATORIO_LINUX --windows-approval APROVACAO_WINDOWS --linux-approval APROVACAO_LINUX
```

O comando exige dois relatórios `apollo-office.host-inventory/v4`, contas sem elevação, sistemas x64 e identificadores de instalação distintos. Recusa a indicação de revisão Windows desatualizada e verifica a coerência da compilação declarada. Confere a assinatura dos bytes originais do manifesto, os dois executáveis, os IDs das imagens, as aprovações assinadas e os períodos de validade na recolha e na comparação. Se uma prova expirar ou mudar, obtenha a prova atual e repita o ensaio completo. A prova SQLite de cada máquina tem de corresponder à verificação repetida pelo comparador.

Para migrar de v3, atualize também o verificador e volte a recolher ambos os inventários com um novo valor comum. Não edite os relatórios antigos. Os pedidos de diagnóstico v1 e v2 mantêm o formato anterior quando omite `--sqlite-runtime`.

O resultado `offline_comparison_only` identifica os hashes dos ficheiros comparados. O valor comum serve para evitar trocas de relatórios entre ensaios. Não autentica a origem nem impede alterações por quem controla os relatórios. O identificador comparado vem da configuração da VPN. Confirme no arranque o vínculo à base local, a conta, as permissões e os controlos de rede. Continuam obrigatórios os testes remotos de isolamento, coordenação e recuperação.

Para reproduzir o teste de processo, acrescente `--comparison-approval CAMINHO` ao [ensaio de atualização](../quality/private_release_acceptance.py). Use apenas aprovações descartáveis de ensaio válidas para a mesma chave pública de teste. A prova lê o registo local real e simula os dois relatórios, incluindo a interface e os sistemas. Nunca use a chave de produção para assinar dados simulados.

## Assinatura antes do arranque

Usar o [guia de distribuição privada](distribuicao-privada.md) nas duas instalações x64. O perfil privado exige o comprovativo da versão instalada e a chave pública Ed25519 independente. Com o serviço parado, verificar o pacote de quatro ficheiros com um programa de confiança e usar `register-release` antes de abrir o painel. A atualização exige versão superior e mantém o comprovativo da versão anterior com a cópia da base de dados. Uma reversão pausa o escritório. Verificar os recibos antes da retoma.

## Base de dados do serviço

Compilar a partir da raiz do checkout com `cargo build --release --locked` e manter [.cargo/config.toml](../.cargo/config.toml). Utilizar a mesma configuração para os testes e o executável de recuperação. Uma compilação diferente pode concluir a ligação do executável e ser recusada ao abrir a base. Confirmar com `cargo test --locked db::security`, `cargo test --locked upd::` e o teste de arranque em dados descartáveis.

O daemon passou a rusqlite 0.44 com [SQLite 3.55.0](https://sqlite.org/releaselog/3_55_0.html). O esquema do Apollo Office usa tabelas, JSON, triggers e WAL. Não requer índices FTS ou extensões carregáveis. A compilação omite estas capacidades, incluindo o módulo abrangido pelas duas correções posteriores de [FTS5](https://github.com/sqlite/sqlite/commit/2f98790dd224128726c92a5771334d50fbab5f3a) e [leitura de índices](https://github.com/sqlite/sqlite/commit/2e21a28e8d6f579abceae3e995797a866e83356e). A [configuração defensiva](https://sqlite.org/security.html) também se aplica à verificação das cópias e à reserva de escrita durante atualizações. O [worker](worker-security.md) conserva FTS com as correções próprias para os projetos que o utilizam.

A opção `--sqlite-runtime` abre uma ligação em memória com a mesma política das ligações de serviço. Confirma a [versão e origem](https://sqlite.org/c3ref/libversion.html) revistas, as opções efetivas e os módulos disponíveis. Exercita JSON e um trigger, verifica a integridade da tabela de ensaio e fecha a ligação. Não lê `office.db`. A versão 3.55.0 e o identificador de origem constam do registo KB-SQLITE-DAEMON. Uma atualização da biblioteca exige revisão do novo identificador, do código integrado, do bloqueio Cargo, das opções e da prova independente. A origem declarada pela biblioteca não autentica o executável. Verifique a assinatura, a cópia e o restauro em separado.

Antes da atualização, suspender admissões, drenar e [verificar a integridade](distribuicao-privada.md#integridade-da-base-e-do-restauro) de uma cópia do par executável/base. O diretório de dados em Linux pode apontar para um volume dedicado da conta do serviço. O daemon resolve a raiz antes de adquirir os bloqueios, exige modo 0700 e rejeita ficheiros de bloqueio e bases com ligações simbólicas ou físicas adicionais. Uma instalação antiga que usa um diretório partilhado deve ser migrada para um diretório privado em isolamento. Não reutilizar uma base personalizada com tabelas virtuais, extensões ou identificadores tratados como literais. Ensaiar a abertura e a reversão numa cópia isolada e manter o original até confirmar o sucesso. A remoção segura de registos SQLite não elimina cópias, snapshots ou ficheiros WAL antigos. Proteger o volume e as cópias separadamente.

A versão 24/25 introduziu recibos para novos pedidos privados após o merge. A migração para 26/27 guarda a ativação do repositório em cada nova admissão de Actions e exige que a aprovação privada pendente do Vet corresponda ao recibo da instalação. A versão superior mantém a proteção dos níveis de confiança. A migração conserva os recibos anteriores sem lhes atribuir a ativação atual.

Se surgir um pedido sem prova, suspenda a fila afetada. Reconcilie o pedido e quaisquer efeitos remotos anteriores, incluindo referências Git e comentários já confirmados. Reveja o caso antes de admitir trabalho novo. Não edite a fila, os recibos ou a versão da base. Para voltar a uma versão incompatível, restaure o par executável/base anterior à migração, com o serviço parado e as admissões suspensas.

## Armazenamento e migração

Criar um diretório novo para o programa com `--data CAMINHO init-storage` no verificador de confiança. O comando recusa um destino existente. Usar outro diretório novo para dados. O serviço também o pode criar no primeiro arranque. Verificar os ancestrais dos dois diretórios e impedir escrita, renomeação e remoção por outras contas. Usar discos locais sem sincronização. Uma conta comprometida com os privilégios do serviço ou de administrador continua a ter acesso aos dados.

- Em Windows, escolher um volume local fixo com ACL persistentes e sem pontos de reanálise. A [criação](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createdirectoryw) aplica a DACL protegida com herança para ficheiros e diretórios. A [leitura pelo identificador aberto](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo) verifica o proprietário e as entradas da conta do processo, SYSTEM e Administradores. O serviço recusa listas ambíguas ou partilhadas, bases e ficheiros de bloqueio com ligações adicionais e executáveis registados fora de uma pasta privada.
- Em Linux, usar a conta do serviço e modo 0700 para o programa, o seu diretório e a raiz de dados. Reservar `run` para o serviço, com modo 0700. Os ficheiros temporários da sessão MCP são criados exclusivamente, com modo 0600. A credencial é independente do nome do ficheiro. Uma interrupção abrupta pode deixar ficheiros órfãos. Após parar o serviço e confirmar que os processos terminaram, remover apenas os ficheiros temporários identificados. Não restaurar sessões nem misturar diretórios de trabalho.
- Para migrar, suspender novas tarefas e drenar. Com o serviço parado, guardar o par executável/base verificado, credenciais e comprovativos em armazenamento protegido separado. Criar os novos diretórios. Copiar o conteúdo validado, preservando a coerência da base, os recibos e a identidade da instalação. Em Windows deixar os novos ficheiros herdar as ACL de destino. Evitar mover ficheiros no mesmo volume ou importar permissões antigas. Verificar a assinatura e executar `status` antes de retomar. Manter a cópia anterior isolada até passar o ensaio de recuperação. Evitar executar a cópia antiga e a nova com a mesma identidade.

### Cofre dos fornecedores

Cada instalação tem uma chave própria. Os novos registos vinculam o fornecedor e a instalação à autenticação AES-GCM. Uma chave de API tem entre 1 e 8192 caracteres ASCII visíveis sem espaços. Para remover uma credencial antiga, escrever um único espaço no campo correspondente e guardar. O painel autenticado envia a cadeia vazia apenas para esse fornecedor. Um campo intocado preserva a credencial. As credenciais antigas sem vínculo exigem nova introdução a partir da fonte de confiança. Não copiar linhas entre fornecedores nem usar a base como arquivo de recuperação de chaves.

- Em Windows o perfil privado usa o Gestor de Credenciais da conta do serviço, no destino `ApolloOffice/vault/<identificador>`. O primeiro registo cria a chave apenas com o cofre vazio e confirma o valor por nova leitura. Um erro de acesso ou escrita impede a operação.
- Em Linux, para guardar chaves de API no perfil privado, definir `APOLLO_OFFICE_VAULT_KEY_FILE` com um caminho absoluto externo ao diretório de dados e aos projetos. Provisionar 32 bytes aleatórios independentes em Base64 normal, numa linha, ficheiro regular da conta do serviço, modo 0400 ou 0600, sem ligações adicionais ou simbólicas. Garantir que o diretório pai também é privado. É possível arrancar sem este ficheiro quando não são usadas credenciais do cofre.
- Remover a variável `APOLLO_OFFICE_VAULT_RESET`. O perfil privado recusa `APOLLO_OFFICE_VAULT=file` e a presença de `vault.key` na raiz de dados. Se existir uma chave anterior, preservá-la na cópia protegida e retirar apenas a cópia da nova instalação. Fora do perfil privado, ficheiros antigos de Windows precisam de seleção explícita com `APOLLO_OFFICE_VAULT=file`. Nunca reinicializar o cofre após uma falha de leitura. Restaurar o segredo correto ou, após confirmar que as credenciais foram guardadas separadamente, remover cada entrada pelo painel autenticado antes de voltar a introduzi-la.

## Executáveis da conta de serviço

1. Suspenda admissões e termine os trabalhos antes de trocar um programa. Instale os executáveis verificados fora dos repositórios e dos diretórios de trabalho. Guarde os caminhos, versões e comprovativos de origem para ambos os sistemas.
2. Use caminhos absolutos para `APOLLO_OFFICE_GIT`, `APOLLO_OFFICE_GH`, `APOLLO_OFFICE_DOCKER` e `APOLLO_OFFICE_BASH` quando definir estas variáveis. Um valor presente, mesmo vazio, impede a procura automática. Se as omitir, limite o `PATH` do serviço a diretórios de confiança. Em Windows, a procura de Bash usa o Git para Windows. Para autorizar uma CLI de fornecedor, indique sempre o caminho explícito e configure o respetivo modelo.
3. Em Windows, use o `.exe` real num volume fixo local com ACL persistentes. Não use atalhos, pontos de reanálise, `.cmd` ou `.bat`. A conta do serviço, SYSTEM, Administradores ou TrustedInstaller têm de ser proprietários de cada componente do caminho. Outros utilizadores podem ler e executar programas partilhados. Recuse [permissões de alteração, eliminação ou substituição](https://learn.microsoft.com/en-us/windows/win32/fileio/file-access-rights-constants) no executável e nos diretórios. O diretório imediato também não pode permitir a criação de ficheiros ou subdiretórios por terceiros. Os dados privados continuam a exigir ACL exclusivas.
4. Em Linux, use o caminho canónico de um ficheiro regular executável, sem setuid, setgid nem escrita por grupo ou terceiros. A conta do serviço ou root deve deter o ficheiro e cada diretório. A mesma restrição de escrita aplica-se aos diretórios. A única exceção é um antepassado acima do diretório imediato com [sticky bit](https://man7.org/linux/man-pages/man2/unlink.2.html), que protege a entrada existente. Prefira uma árvore de instalação dedicada.
5. Reinicie com a conta de serviço. Confirme o diagnóstico das ferramentas, `inspect-host --docker` e `verify-worker` antes de reabrir a fila. Se uma verificação falhar, reponha o caminho e a instalação de confiança. Não alargue permissões da conta. A validação repete-se no lançamento. A confiança na atualização do binário, nos intérpretes, bibliotecas e subprogramas continua a depender da administração dos hosts.

## Autorizar modelos

Uma credencial ou uma lista de modelos guardada no painel não concede permissão para enviar dados. Sem autorização válida, o painel privado continua disponível e o serviço recusa invocações e consultas de quota aos fornecedores. Preparar um ficheiro próprio em cada instalação antes de desbloquear a fila.

1. Definir `APOLLO_OFFICE_PROVIDER_APPROVALS` com um caminho absoluto externo aos dados e aos projetos. Usar um ficheiro regular sem ligações e um diretório privado. Em Linux usar o proprietário do serviço e modo 0400 ou 0600. Em Windows aplicar a proteção NTFS da [conta do serviço](#armazenamento-e-migração).
2. Criar um objeto JSON UTF-8 de até 64 KiB. O exemplo está fechado. Substituir `instance` pelo identificador local e `expires_at` por uma data futura em segundos Unix inteiros. Um prazo em milissegundos é inválido. Incluir em `providers` apenas pares autorizados individualmente, até 128. Campos desconhecidos, chaves repetidas ou pares duplicados invalidam a política.

```json
{
  "version": 1,
  "instance": "SUBSTITUIR_PELO_IDENTIFICADOR_LOCAL",
  "expires_at": 0,
  "providers": []
}
```

3. Cada entrada exige os três campos `provider`, `model` e `access`. Por exemplo, `{"provider":"cc","model":"sonnet","access":"subscription"}` só se aplica com autorização explícita para esse modelo e conta. O identificador de modelo é o valor depois do primeiro separador do fornecedor. Um nome vazio só é válido para o modelo predefinido de Codex e requer autorização expressa desse valor. Preferir o nome exato quando o modelo tem de ficar fixo.
4. Substituir o ficheiro de forma atómica no mesmo volume e conferir o catálogo no painel. Iniciar o serviço com os caminhos corretos. Alterações dos caminhos exigem reinício. O serviço relê as autorizações antes do despacho e das operações MCP. Remover o par impede novas operações. Uma chamada já enviada pode concluir e consumir quota. Para rodar contas, suspender admissões, terminar os trabalhos em curso e confirmar os recibos antes da substituição.

| Fornecedor | Valor de `access` | Requisitos adicionais |
| --- | --- | --- |
| `cc`, `codex` | `subscription` | Conta e modelo autorizados. Definir `APOLLO_OFFICE_CLAUDE` ou `APOLLO_OFFICE_CODEX` com o [executável de confiança](#executáveis-da-conta-de-serviço). |
| `nvidia`, `mistral`, `groq` | `free` | Modelo gratuito suportado e [prova específica da conta](free-first.md) em `APOLLO_OFFICE_FREE_APPROVALS`, protegida como a política. Os dois ficheiros são obrigatórios mesmo fora do modo de prioridade gratuita. |
| `opencode` | `free` | Só no Linux, com [adaptador privado](free-first.md#opencode-acp-adapter-linux-optional) configurado de forma independente e socket da conta em diretório privado. |
| `anthropic`, `openai`, `gemini` | `api` | Autorização explícita de custo, credencial válida e orçamento. O modo de prioridade gratuita recusa estas rotas. |

Os limites de utilização, as pausas, a revisão independente e as regras de seleção continuam a aplicar-se. A API usa apenas destinos internos ao programa, sem redirecionamentos nem proxy automático. Retirar configurações antigas de destino antes de reativar a conta. Confirmar também as configurações próprias de cada CLI e restringir as saídas na firewall. O serviço não controla os destinos que um executável de terceiros contacta por conta própria.

A edição de ficheiros por MCP exige um caminho relativo ao checkout do trabalho privado. Não aceita ligações simbólicas, ficheiros com ligações rígidas adicionais nem metadados Git. O limite de edição é 16 MiB. Operações inválidas num lote impedem o seu início quando a validação de estrutura falha. Uma falha de execução a meio do lote não desfaz operações que já terminaram.

O perfil privado desativa notificações externas e a criação de chaves de receção. A chave antiga pode ser revogada localmente. Os tokens de API são de leitura local, geridos no computador do serviço. Evitar credenciais em URLs. Uma credencial de relatórios de uma instalação antiga com registo ambíguo exige revogação e nova emissão.

## Identidade e credenciais

1. Usar contas locais de serviço distintas em Windows e Linux. Cada sistema mantém o seu diretório de dados, SQLite, chaveiro, fila, cache e motor Linux. Nunca copiar a base entre instalações ativas. Verificar a conta autenticada em `gh` para github.com e limitar o seu acesso aos projetos aprovados. A autorização individual no Apollo Office continua obrigatória.
2. Em cada máquina gerar um identificador independente com `python -c "import secrets; print(secrets.token_hex(16))"`. Definir `APOLLO_OFFICE_PRIVATE_INSTALLATION` com estes 32 caracteres hexadecimais minúsculos. Não reutilizar o mesmo valor em duas máquinas. A base fica vinculada a esse valor. Uma configuração ausente ou diferente impede o arranque da base vinculada.
3. Para a coordenação, usar um token fine-grained diferente por instalação, exclusivo do repositório privado de controlo. Limitar a [Contents com escrita](https://docs.github.com/en/rest/git/commits) e metadados necessários. Guardar a validade, identificação e data de rotação no inventário do proprietário. O token de trabalho usado pelo `gh` tem de ser diferente. Para leitura de [execuções](https://docs.github.com/en/rest/actions/workflow-runs) precisa de Actions com leitura. As operações de projeto requerem as permissões das funcionalidades efetivamente autorizadas. Não atribuir administração ao daemon.
4. Em Windows, usar `provision-secret coordination` na conta de serviço. O destino local é `ApolloOffice/coordination/<identificador>`. Deixar `APOLLO_OFFICE_COORDINATION_TOKEN_FILE` por definir. Em Linux, indicar nessa variável o caminho absoluto canónico de um ficheiro regular da conta de serviço com modo 0400 ou 0600. Manter o diretório reservado à conta e fora de pastas partilhadas, volumes de trabalho e backups de projeto. O leitor recusa ligações simbólicas, múltiplas ligações físicas, FIFOs e outros proprietários. Nunca colocar o valor de um token em argumentos, configuração do repositório ou logs.
5. Manter `APOLLO_OFFICE_INBOUND_REPORTS` ausente ou a zero. O perfil ativa a consulta de Actions automaticamente e rejeita a desativação por `APOLLO_OFFICE_ACTIONS_POLL=0`. Fora do perfil, `APOLLO_OFFICE_ACTIONS_POLL=1` permite ensaiar apenas a observação. Não concede direito de criar trabalhos. O perfil de produção não recebe relatórios.
6. Antes de ativar, verificar que o repositório de controlo é privado, sem colaboradores adicionais, workflows ativos, regras que impeçam as reservas ou automação de terceiros. O daemon verifica conta, ID do repositório, visibilidade, permissões, ramo principal e raiz fixada. A credencial mínima não comprova sozinha a configuração de administração, a exclusividade dos tokens ou a separação física das duas máquinas.

### Conferir os acessos ao repositório de controlo

Execute `python quality/coordination_acceptance.py --check-policy` no posto de administração com o GitHub CLI autenticado pelo proprietário. Este modo só envia pedidos GET. Não crie novas permissões para o daemon. A consulta depende de acesso do operador aos [convites](https://docs.github.com/en/rest/collaborators/invitations#list-repository-invitations), [chaves de implantação](https://docs.github.com/en/rest/deploy-keys/deploy-keys#list-deploy-keys), [webhooks](https://docs.github.com/en/rest/repos/webhooks#list-repository-webhooks) e [permissões de Actions](https://docs.github.com/en/rest/actions/permissions#get-github-actions-permissions-for-a-repository).

O verificador confere a conta e a raiz fixa antes e depois do inventário. Exige o proprietário como único colaborador, Actions desativado e ausência de convites, chaves de implantação e webhooks. Uma lista incompleta, uma consulta indisponível ou acesso adicional impedem o resultado. O JSON só regista uma observação. Confirme à parte as aplicações instaladas, os âmbitos e a separação dos tokens e as regras aplicáveis às referências de reserva.

O daemon consulta a [lista de colaboradores](https://docs.github.com/en/rest/collaborators/collaborators#list-repository-collaborators) com acesso de leitura de metadados. O utilizador continua a ser o proprietário. O campo de administração da conta devolvido pelo GitHub identifica o papel do proprietário. Não atribua a permissão administrativa ao token do serviço. As consultas de coordenação recusam respostas [com paginação](https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api). Se uma consulta falhar, corrija os acessos e aguarde a retoma da quota antes de reconciliar. Não apague recibos nem recrie referências manualmente.

### Provisionar no Windows

Usar uma conta de serviço com perfil carregado. Registar o executável assinado e parar o serviço. Configurar a identidade e a chave pública da instalação nessa conta. Correr os comandos seguintes numa consola local segura, apenas para as entradas em falta. O programa pede o valor sem eco. Manter a chave de recuperação do cofre fora da máquina. A coordenação é obrigatória no perfil privado. O segundo comando é para instalações com VPN. O terceiro permite provisionar antecipadamente uma chave aleatória de 32 bytes em Base64 de que exista cópia segura.

```powershell
& $app --data $Dados provision-secret coordination
if ($LASTEXITCODE) { throw 'Coordenação indisponível' }
& $app --data $Dados provision-secret vpn-key
if ($LASTEXITCODE) { throw 'Chave HTTPS indisponível' }
& $app --data $Dados provision-secret vault
if ($LASTEXITCODE) { throw 'Cofre indisponível' }
```

O serviço verifica a identidade associada à base e [a persistência do Gestor de Credenciais](https://learn.microsoft.com/en-us/windows/win32/api/wincred/ns-wincred-credentialw). Só aceita entradas genéricas `CRED_PERSIST_LOCAL_MACHINE` para a conta atual e esta máquina. Não usar credenciais de sessão ou empresariais. A opção `--stdin` destina-se a uma ligação direta por pipe de um gestor de segredos de confiança. Nunca incluir o valor no comando, histórico, argumentos, ficheiro de configuração ou ambiente. Antes de rodar, parar todos os processos dessa instalação, assegurar a recuperação do valor anterior e remover só o destino exato no Gestor de Credenciais. O comando recusa substituir uma entrada. Não alterar o destino por outro processo durante a operação. Revalidar o arranque, a coordenação e o acesso HTTPS antes da retoma.

## Painel local e HTTPS pela VPN

O acesso local continua em loopback. Na primeira vinculação ao perfil privado, todos os códigos e sessões anteriores são revogados na transação que regista a instalação. Para voltar a entrar, correr `apollo-office login-link` na conta do serviço e abrir o endereço local no prazo de dez minutos. O arranque privado deixou de escrever um código no log. O acesso remoto é opcional e vem desligado. Deixar todas as variáveis `APOLLO_OFFICE_VPN_*` ausentes para operar apenas em loopback.

### Sessões locais e conta Google

Com `--port 0`, o sistema atribui uma porta local disponível. O serviço guarda a porta efetiva para o comando `login-link`. Uma porta gravada que não seja um inteiro entre 1 e 65535 impede a emissão do código. Reiniciar o serviço e confirmar o endereço antes de pedir um novo código.

O uso de Google é opcional e continua limitado ao acesso local. Se o proprietário já configurou `APOLLO_OFFICE_GOOGLE_ID` e `APOLLO_OFFICE_GOOGLE_SECRET`, usar o endereço `127.0.0.1` emitido por `login-link`, que corresponde à origem do callback registado. Iniciar e concluir o fluxo no mesmo navegador, um pedido de cada vez. A [verificação do estado e PKCE](https://developers.google.com/identity/openid-connect/openid-connect) é acompanhada por um cookie temporário exclusivo do callback. A associação também exige a sessão original ativa. O serviço recusa uma resposta após revogação, substituição de conta ou expiração. O contacto com os dois serviços de identidade usa HTTPS direto sem seguir redirecionamentos. Não enviar credenciais ao servidor de ensaio.

Para mudar de conta, desligar primeiro a existente. Desligar o Google termina todas as sessões e invalida códigos pendentes porque as bases antigas não distinguem sessões criadas por essa via. Voltar a entrar por `login-link`. Quando existir uma sessão remota, emitir outro código com `vpn-login`. Um pedido rejeitado não confirma a alteração da conta. Rever a configuração local, o estado do serviço e o certificado antes de repetir.

### Preparar a rede

O primeiro perfil suportado é WireGuard com IPv4. Reservar uma interface dedicada por instalação. Usar IPs únicos e atribuir a cada dispositivo cliente o seu próprio endereço de origem /32 nas regras do WireGuard. Não usar NAT entre os clientes e o serviço. Restringir a firewall a TCP na interface, endereço, porta e origens individuais autorizadas. Bloquear a mesma porta em todas as outras interfaces. Não ativar encaminhamentos de portas, proxy ou acesso HTTP pela rede. As verificações do programa não configuram a firewall.

Em Linux, instalar o iproute2 do sistema, também necessário para a suite Rust em Linux. O serviço confirma o tipo e o endereço da interface, vincula o socket ao dispositivo com [SO_BINDTODEVICE](https://man7.org/linux/man-pages/man7/socket.7.html) e recusa o arranque se o sistema não o permitir. No arranque e em cada verificação periódica consulta as [rotas IPv4 do kernel](https://man7.org/linux/man-pages/man8/ip-route.8.html) para todos os pares autorizados, com IP de origem e porta TCP do painel. Exige uma resposta unicast por par através da interface configurada. As consultas não enviam tráfego aos pares. Antes de aceitar uma nova sessão exige ainda índice, endereço único e interface ponto a ponto ativa. O controlo periódico pode detetar mudanças entre ligações com atraso. Verifique à parte a atribuição de cada chave a um único /32, a firewall e o caminho de ida e volta com o cliente real.

Em Windows, usar o adaptador [WireGuard Tunnel](https://git.zx2c4.com/wireguard-nt/tree/driver/wireguard.inf), com o modelo [strong host](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_ipinterface_row) e encaminhamento IPv4 desligado em todas as interfaces. O serviço valida o adaptador, o endereço e a rota para cada cliente. Se outra funcionalidade exigir encaminhamento, separar o serviço dessa configuração antes de habilitar o painel. Não conceder privilégios de administrador ao daemon.

### Configurar a identidade HTTPS

Configurar no ambiente da conta de serviço. Os endereços abaixo são exemplos de uma rede de ensaio.

| Variável | Valor esperado |
| --- | --- |
| `APOLLO_OFFICE_VPN_ADDR` | `10.88.0.1:8443`. Endereço IPv4 exato do túnel em espaço RFC 1918 ou 100.64.0.0/10 e porta a partir de 1024. |
| `APOLLO_OFFICE_VPN_INTERFACE` | Nome exato, por exemplo `wg0` ou o alias do adaptador Windows. |
| `APOLLO_OFFICE_VPN_PEERS` | De um a dezasseis IPs distintos, por exemplo `10.88.0.2,10.88.0.3`. Sem espaços, sub-redes ou nomes. |
| `APOLLO_OFFICE_VPN_CERT_FILE` | Caminho absoluto para o certificado de servidor PEM e eventuais intermédios por ordem. O SAN deve conter o IP da instalação. Omitir a raiz. |
| `APOLLO_OFFICE_VPN_CA_FILE` | Caminho absoluto para uma única raiz PEM pública, separada. Verificar a impressão digital por canal independente e configurar a confiança no navegador autorizado. Manter a chave da CA fora das instalações. |
| `APOLLO_OFFICE_VPN_KEY_FILE` | Só em Linux. Caminho absoluto canónico de uma chave PKCS#8 PEM da conta do serviço, num ficheiro regular com modo 0400 ou 0600. |

Em Windows, usar `provision-secret vpn-key` para guardar a chave PKCS#8 DER em Base64 numa única linha. Usar o destino `ApolloOffice/vpn-key/<identificador>` e o mesmo identificador como utilizador. Uma chave ECDSA P-256 cabe no limite de 1280 caracteres. Nunca passar chaves em argumentos, variáveis de ambiente ou repositórios. Proteger os diretórios de certificados, dados, cópias e configuração contra escrita por outras contas. Usar chaves diferentes em cada instalação. A configuração parcial, uma chave incompatível, a falta de confiança na cadeia ou uma interface inválida impedem o arranque. O serviço usa TLS 1.3. Não desativar validação do certificado no navegador.

### Aceder e testar a recuperação

1. Com o serviço ativo e a VPN ligada, executar localmente `apollo-office vpn-login --peer 10.88.0.2`, com a mesma conta, diretório de dados e configuração. Abrir `https://10.88.0.1:8443/auth/vpn` no navegador desse dispositivo. Introduzir o código uma única vez no formulário, dentro de cinco minutos. Não o incluir no URL. A emissão confirma a configuração e a identidade na base. Confirmar a disponibilidade da ligação separadamente.
2. Confirmar o painel e as atualizações em tempo real. O cookie seguro está limitado à instalação, endereço, porta e IP do cliente, com validade máxima de uma hora. Um código ou cookie local não funciona pela VPN. O transporte remoto exclui a API de automação, a emissão de tokens, os handlers internos e o login Google. As operações de escrita e [WebSocket](https://cheatsheetseries.owasp.org/cheatsheets/WebSocket_Security_Cheat_Sheet.html) exigem a origem exata.
3. Ensaiar a recusa a partir da LAN, da Internet e de outro cliente da VPN. Verificar a recusa após expiração, reutilização e encerramento de sessões. Sair de todos os dispositivos revoga sessões e códigos, incluindo os locais. Uma falha de persistência é comunicada e exige nova tentativa.
4. Interromper a interface do serviço. Confirmar o fecho do acesso remoto, a manutenção do acesso local e a ausência de novas atualizações no WebSocket. A monitorização periódica não substitui a firewall. Verificar o túnel e os certificados antes de reiniciar o serviço. Cada reinício invalida as sessões e códigos VPN. Ao rodar ou revogar a chave, fechar o acesso na firewall, parar o serviço após drenar, substituir a credencial e a cadeia e repetir os ensaios.
5. Conservar, por sistema, a versão do binário, os resultados de conectividade, o estado da firewall e as horas das provas sem registar códigos, cookies ou chaves. A suite de transporte usa TLS real em loopback e dados de interface de ensaio. A aceitação em duas redes reais continua em aberto.

## Origem do código

A conta de operação precisa de leitura de conteúdos, metadados, [atividade do repositório](https://docs.github.com/en/rest/repos/repos#list-repository-activities) e [commits das PRs](https://docs.github.com/en/rest/pulls/pulls#list-commits-on-a-pull-request). Usar apenas `github.com`. O perfil privado recusa um destino alternativo em `GH_HOST` ou `APOLLO_OFFICE_REMOTE`. A identificação automática dos modelos continua obrigatória. Os identificadores de modelo conhecidos nunca concedem acesso. Uma coautoria sem correspondência exata bloqueia o trabalho.

- A autorização individual do repositório estabelece a confiança inicial no histórico. O serviço valida a atualização observada da branch predefinida, a PR integrada quando exista, a conta, as duas origens, o autor e o committer. Um commit da interface GitHub exige assinatura verificada se o committer for `web-flow`. Num envio direto, a cadeia deve chegar à ponta anterior em até 100 commits de um só progenitor. Uma referência alterada à força na branch predefinida exige intervenção.
- Cada PR em análise tem até 100 commits. A atividade da branch de origem tem de ser contínua até à criação, em até 100 eventos, todos do titular. A remoção da branch depois do fecho exige correspondência com o último SHA. Se o GitHub já não fornecer a prova necessária, o serviço suspende a operação. O cruzamento de ficheiros usa a [comparação dos dois SHAs](https://docs.github.com/en/rest/commits/commits#compare-two-commits) e exige a contagem exata até 300 ficheiros. Uma resposta parcial mantém o bloqueio.
- As listas de PRs associadas e de commits da PR e a comparação têm de caber numa resposta completa. Um cabeçalho `Link` nestas operações impede a autorização, mesmo que o corpo pareça completo. Ao verificar o histórico, podem existir eventos anteriores ao ponto de confiança. A [atividade](https://docs.github.com/en/rest/repos/repos#list-repository-activities) pode indicar o cursor `after` seguinte e o [histórico de commits](https://docs.github.com/en/rest/commits/commits#list-commits) pode indicar a página 2. A primeira página tem de provar a cadeia até à criação da branch ou até ao SHA anterior, conforme a operação. O serviço não segue endereços externos.
- O serviço transfere o objeto autorizado para um espelho separado, sem tags, submódulos ou redirecionamentos. O worker recebe um bundle e confirma o SHA antes da preparação. A fila guarda o par de SHAs e a geração da autorização. Uma alteração de CI, reativação ou mudança de alvo exige nova avaliação. A confirmação de um envio já tentado mantém o seu percurso próprio, sem reenvio automático.
- Drenar a fila e guardar a cópia verificada antes da migração. Não reutilizar checkouts privados antigos sem prova. O Hunter verifica os recibos do trabalho original e da descoberta. Textos de relatórios antigos sem proveniência não são fornecidos ao modelo. Reconciliar manualmente as operações pendentes antes de criar trabalho novo.

A atividade e os metadados devolvidos pelo GitHub não provam a autoria física de cada linha nem a ausência de alterações remotas entre observações. Proteger a conta, restringir escrita ao titular e impedir alterações externas nas regras de cada repositório. Verificar os limites de leitura e a reserva de quota nos dois equipamentos.

### Consultar uma issue privada

O serviço verifica a identidade da instalação, a autorização do repositório e do trabalho e a pausa de quota antes de pedir a credencial. Consulta a conta e o repositório com essa credencial. Antes e depois de cada leitura confirma a autorização e a quota. A recuperação de uma PR pode consultar o estado de uma PR fechada. Esta leitura não autoriza repetir a publicação.

A [lista de comentários](https://docs.github.com/en/rest/issues/comments#list-issue-comments) é consultada mesmo quando a contagem é zero. Os identificadores têm de ser positivos e estritamente crescentes. Um comentário externo, repetido ou associado a outra issue suspende a leitura da conversa. As respostas do próprio Apollo contam para a completude e ficam fora do texto enviado à análise. A última consulta tem de devolver a mesma issue. Um resultado diferente exige nova observação. O GitHub não oferece uma transação que congele as páginas entre pedidos.

Limites por consulta da conversa privada, incluindo respostas automáticas do Apollo

- Até 100 páginas de 100 comentários, com a contagem exata indicada pela issue. Cada página tem de indicar as relações de paginação esperadas.
- Até 8 MiB por resposta. Os corpos dos comentários e a última confirmação partilham o limite de 32 MiB. A operação tem 180 segundos após obter a credencial.
- Ao exceder um limite, rever o caso manualmente. Não usar uma lista parcial nem retomar a partir de uma página isolada.

### Consultar revisões privadas

O Watcher observa as PRs integradas. O Steward analisa as abertas e volta a conferir os dados antes de reconhecer comentários ou criar trabalho. Cada [leitura da discussão](../src/origin/reviews.rs) conserva a autorização e a instalação de origem. Antes de obter a credencial, o serviço confirma essas duas identidades e a quota. Volta a verificá-las antes e depois de cada pedido. Uma nova aprovação exige uma nova leitura desde o início.

O serviço confere a conta, o repositório, os commits e a atividade das branches. A PR tem de coincidir com a observação do serviço. Antes de devolver a discussão confere de novo o destino, incluindo o identificador numérico, o HEAD, a base, a data e as contagens. A confirmação de uma entrega anterior após retirada da ficha segue um [percurso separado](#confirmar-uma-entrega-incerta).

| Lista | Prova exigida |
| --- | --- |
| [Comentários gerais](https://docs.github.com/en/rest/issues/comments#list-issue-comments) | Contagem da PR e identificadores crescentes. |
| [Revisões](https://docs.github.com/en/rest/pulls/reviews#list-reviews-for-a-pull-request) | A API REST não indica o total na ficha da PR. Pedir primeiro uma entrada por página e conferir a [última página indicada](https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api). Comparar o primeiro registo com a leitura completa. Exigir identificadores e nós únicos e datas de submissão por ordem. |
| [Comentários de linha](https://docs.github.com/en/rest/pulls/comments#list-review-comments-on-a-pull-request) | Contagem da PR, identificadores crescentes e associação à revisão. Uma referência desconhecida suspende a leitura. Aceitar um comentário antigo com referência nula apenas na ausência de rascunhos. |

A conta titular tem de coincidir pelo nome e pelo ID. Um autor externo suspende toda a leitura. As respostas automáticas do Apollo e as revisões pendentes, incluindo os comentários de linha associados, contam para a completude e ficam fora das instruções. Para PRs abertas com pedidos de alteração, o serviço faz uma [consulta GraphQL](https://docs.github.com/en/graphql/reference/pulls#pullrequestreview) fixa por HTTPS de saída com a mesma credencial. Os parâmetros são enviados à parte. A consulta confirma as permissões de escrita, as identidades da conta, da PR e dos autores e os identificadores REST e GraphQL de cada pedido de alteração.

Cada lista admite até 100 páginas de 100 entradas. Os pedidos de confirmação, a origem e as listas partilham um limite de 32 MiB de respostas, com até 8 MiB por resposta e 180 segundos para o inventário. Perante uma página ausente, uma ligação de paginação ambígua, uma resposta parcial ou um limite atingido sem prova completa, conservar os pedidos pendentes. Não reutilizar uma página isolada. O GitHub pode mudar entre leituras. A confirmação local não reserva o estado remoto.

### Sugerir comandos para um repositório privado

Ao adicionar um repositório, o serviço consulta apenas a conta e os metadados desse repositório. Guarda os identificadores numéricos e deixa a execução em pausa, com os comandos em branco. Se o nome for reutilizado por outro repositório, a identidade original continua a impedir a substituição.

Para obter uma sugestão sem ativar o repositório, abra a ficha no painel autenticado e escolha **Autorizar leitura e detetar testes**. A autorização abrange esse pedido e essa versão da ficha. Se uma ficha antiga ainda não tiver identificadores, a primeira confirmação fixa apenas a identidade e invalida o pedido original. Confirme de novo para ler a configuração. Se perder a resposta, reabra a lista. A sugestão mostra a revisão consultada. Reveja os comandos antes de guardar. Também pode introduzi-los manualmente.

O serviço verifica a origem antes de ler ficheiros e depois da última leitura. Consulta o [commit](https://docs.github.com/en/rest/git/commits#get-a-commit-object), as [árvores](https://docs.github.com/en/rest/git/trees#get-a-tree) e os [ficheiros](https://docs.github.com/en/rest/git/blobs#get-a-blob) pelo identificador de cada objeto. Confere o endereço, o tamanho e os [identificadores Git](https://git-scm.com/book/en/v2/Git-Internals-Git-Objects) das árvores e dos ficheiros a partir dos dados recebidos. Não segue ligações simbólicas, submódulos ou endereços fornecidos no conteúdo. O identificador de objeto serve para conferir os bytes. A autenticação, a política de origem e as assinaturas de distribuição mantêm os controlos próprios.

O pedido permite até 32 consultas de dados ao GitHub, 4096 entradas por árvore consultada, 1 MiB por ficheiro e 2 MiB de conteúdo no conjunto. Se a seleção de Python depender dos workflows, admite até quatro ficheiros YAML. Uma resposta parcial, uma origem alterada ou uma permissão revogada impede a sugestão. A deteção não guarda os comandos, não ativa o repositório nem inicia trabalhos.

### Alterar ou remover uma ficha privada

Reabra o painel depois de atualizar o serviço. Ao guardar ou remover um repositório, o browser envia a geração observada nessa ficha. Depois de uma gravação confirmada o painel passa a utilizar a nova geração. Se outro separador tiver guardado ou recriado o registo, reabra a lista e reveja as alterações antes de repetir. Uma resposta em falta exige a mesma confirmação. O painel mantém as alterações feitas durante a gravação assinaladas como pendentes.

No primeiro pedido para ativar uma ficha sem identidade numérica, o serviço só regista os identificadores. Confirme novamente a ativação após rever os comandos. Qualquer edição que deixe o repositório ativo exige nova confirmação da identidade no GitHub, incluindo alterações parciais. Para suspender ou remover, basta a decisão autenticada local, sem consulta ao GitHub. Uma ficha de outro titular proveniente de uma cópia antiga só pode ser removida se estiver em pausa e sem associação. A remoção de um repositório identificado conserva a identidade sem aprovação, mesmo que o nome venha a ser reutilizado.

O endpoint privado `POST /api/repo` exige o campo `generation` para `set`, `del` e `detect`. Use a propriedade `merge_activation` da ficha escolhida em `GET /api/cfg`. Uma resposta `identity_only` confirma apenas a identidade. A gravação devolve `saved` e a nova `generation` após confirmar os campos na transação. São rejeitados campos desconhecidos, valores ambíguos, limites excedidos e comandos com mais de 4000 bytes. Ao indicar um orçamento ou um limite de trabalhos, use zero apenas se quiser retirar esse limite. Uma gravação invalida observações anteriores, incluindo as de trabalho ainda dependente dessa autorização.

Em ambos os perfis, guardar definições deixou de apagar os bloqueios de CI. Corrija a causa da falha e confirme o avanço da branch predefinida. A reconciliação do CI verifica se uma nova revisão substitui a revisão bloqueada antes de limpar o registo.

### Transferir definições entre instalações

Em **Settings → System → Transferir configuração**, guarde o ficheiro numa pasta privada. Reveja os comandos, as instruções dos repositórios, os modelos e os limites de despesa antes de confirmar a importação. O ficheiro contém texto livre. Pode incluir informação confidencial colocada pelo utilizador nos comandos ou nas instruções. Para recuperar a base de dados, as filas e os recibos, use a [cópia de recuperação assinada](distribuicao-privada.md).

- O ficheiro JSON aceita até 1 MiB, 500 repositórios e 50 máquinas. A instalação privada só admite a máquina `local` com Docker, sem SSH nem execução direta. A conta tem de ser a do titular e o repositório de coordenação fica excluído. Uma linha inválida, um nome repetido ou um conjunto final que exceda os limites impede a gravação completa.
- Os campos portáteis são os modelos autorizados, o número de Hunters, os limites diários, a tabela de preços e o horário. Ficam na instalação as credenciais do serviço, os endereços de notificação, as políticas de utilização de recursos, as opções locais de execução e a decisão de instalar atualizações. Para importar modelos, autorize-os primeiro no destino. Uma cópia antiga pode incluir interruptores locais, que não substituem os do destino.
- As fichas e as máquinas existentes mantêm os valores locais. As novas entram em pausa, sem aprovação nem autorização para fechar pedidos. Reveja o conteúdo e confirme [a identidade e a ativação](#alterar-ou-remover-uma-ficha-privada) de cada repositório. Verifique a aprovação assinada do worker antes de ativar a máquina.
- Para migrar uma cópia antiga, preserve o original. Elimine da cópia de trabalho as máquinas remotas, as fichas de outros titulares e os campos de credenciais. Conserve as listas completas dos registos a importar. Se a exportação falhar, corrija a ficha, o nível de confiança, o tamanho ou a disponibilidade da base antes de repetir.

O painel transfere os bytes originais de `GET /api/export` para o ficheiro e envia o ficheiro diretamente para `POST /api/import`. A importação exige a sessão da instalação de destino, origem válida, JSON e `X-AO: 1`. O sucesso devolve `ok` e `m`. Releia `GET /api/cfg` para atualizar clientes que consumiam `cfg` na resposta. Se a ligação se perder, confira as definições guardadas antes de repetir.

## Worker privado por autorização

Cada instalação usa o motor Docker local em modo Linux. A admissão exige o ID integral da imagem e uma [aprovação de segurança assinada](worker-security.md#aprovação-do-worker-antes-de-qualquer-trabalho-privado). Para migrar antes de dispor da aprovação, drene a fila, desative a máquina local e retire **ambas** as variáveis do worker com o serviço parado. O painel pode então arrancar para manutenção. O serviço recusa uma configuração incompleta. Os modos nativo, partilhado e SSH ficam bloqueados para trabalhos privados, incluindo os de repositórios de confiança. Nenhuma credencial de GitHub, do fornecedor ou da VPN deve ser montada no worker.

Verifique o cliente Docker conforme os [requisitos dos executáveis](#executáveis-da-conta-de-serviço). Conserve o identificador imutável do worker aprovado ao mudar o cliente.

1. Suspenda admissões, conclua a fila e guarde o executável, a base, os recibos e uma cópia recuperável dos dados necessários. Um checkout privado anterior sem vínculo ao worker não é retomado automaticamente. Reconcilie os efeitos pendentes antes de substituir máquinas, mudar a autorização ou trocar a imagem.
2. Verifique a origem, assinatura e integridade da imagem candidata. Repita a [análise integral e independente](worker-security.md) no motor que a vai executar. A identificação de conteúdo só garante a escolha do objeto local. A decisão de aprovação precisa das análises, dos ensaios e da assinatura do artefacto. Não use a imagem de outro ensaio como aprovação local.
3. Defina `APOLLO_OFFICE_WORKER_IMAGE_ID` no serviço com o campo `Id` completo observado por `docker image inspect` e comparado com a identificação verificada nessa instalação. O formato é `sha256:` seguido de 64 dígitos hexadecimais minúsculos. Não use uma etiqueta, um prefixo ou o hash do arquivo exportado. Defina também `APOLLO_OFFICE_WORKER_APPROVAL` com o caminho absoluto do ficheiro de aprovação verificado. Use um ficheiro normal com uma única ligação, sem redirecionamentos. Em Linux, use o proprietário do serviço e modo 0400 ou 0600. Em Windows, coloque-o num diretório protegido criado por `init-storage` e confirme a ACL efetiva. Use a chave pública já validada em `APOLLO_OFFICE_UPDATE_PUBKEY`. No painel selecione a máquina local com Docker. Pode desativá-la sem iniciar o motor.
4. Confirme a política de acesso ao motor. Em Windows o cliente usa o canal local `npipe:////./pipe/docker_engine`. Em Linux usa `unix:///var/run/docker.sock` ou o [motor sem privilégios de root](https://docs.docker.com/engine/security/rootless/) do próprio utilizador, se `DOCKER_HOST` indicar exatamente `unix:///run/user/<uid>/docker.sock`. Restrinja a conta do serviço. Um socket Docker com privilégios de root dá controlo do host. Os contextos e proxies da configuração pessoal do Docker não são transferidos para o worker.
5. Cada combinação de instalação, autorização do repositório, máquina, motor, imagem e limite de CPU usa um contentor e um volume próprios. A reserva é confirmada em SQLite antes de transferir o checkout. Uma alteração do vínculo impede a execução, a retoma e a reutilização da cache de resultados de CI. A reconciliação de uma publicação anterior continua a exigir o recibo original.
6. Verifique [cgroup v2](https://docs.docker.com/engine/containers/runmetrics/#running-docker-on-cgroup-v2), o perfil seccomp e os limites efetivos. Cada contentor tem 4 GiB de memória, zero swap e 512 processos. O motor precisa de pelo menos 7 GiB de RAM e o volume precisa de 5 GiB livres para iniciar trabalho. Dimensione a concorrência para a memória e o espaço totais disponíveis. O processo corre com UID e GID 65532, sem capacidades ou elevação de privilégios, com raiz de leitura, `/tmp` temporário sem execução e [rede desativada](https://docs.docker.com/engine/network/drivers/none/).
7. Teste os comandos de cada projeto com dependências já disponíveis e verificadas. A aplicação transfere código por bundle. Uma instalação que precise de descarregar pacotes durante o trabalho fica bloqueada. Não ligue o contentor à Internet nem monte caches partilhadas para contornar esta restrição.
8. A manutenção automática atua apenas sobre a cache npm de um worker ativo identificado durante uma reserva da máquina sem trabalhos em curso. Um volume associado a outro contentor, uma montagem do host, uma configuração inesperada ou uma credencial de proxy impede a utilização. Conserve os volumes antigos para recuperação até reconciliar todos os trabalhos. Nunca execute limpeza global do motor.

### Verificar antes de atualizar

Depois de validar a assinatura do executável e de fixar a imagem no ambiente da conta do serviço, execute `apollo-office verify-worker` em Linux ou `.\apollo-office.exe verify-worker` em PowerShell. Use o executável candidato. Guarde a saída com os resultados da análise. O comando consulta apenas o motor local e a imagem existente. Não cria base de dados nem contentor, não consulta credenciais e não transfere imagens. Compare o ID, a arquitetura, a versão do Docker, o kernel Linux reportado pelo motor, a memória, os processadores, o cgroup e o seccomp. Em Windows, este kernel é o do motor Linux. Confirme à parte o estado do Windows e do Docker Desktop.

A revisão das ferramentas exigida é `2026.12.27.2`. A etiqueta `io.apollo-office.worker-tools` serve apenas para verificar compatibilidade. O comando de compatibilidade não verifica a assinatura da aprovação. Execute também `verify-worker-approval` e confirme o vínculo à imagem com `inspect-host --approved-worker`. O serviço relê a aprovação ao reativar a máquina, reservar trabalho, retomar um pedido ou iniciar um comando privado. Se for retirada ou expirar, as novas operações são recusadas. Não conte com isso para terminar um processo que já esteja em execução. Uma imagem antiga ou com arquitetura divergente impede a utilização. Se o motor ou a imagem configurada estiverem indisponíveis no primeiro arranque de uma atualização, o serviço tenta reverter antes de abrir o SQLite. Mantenha a imagem anterior e a respetiva configuração até confirmar o novo arranque e verificar a fila. Após reversão, confirme a pausa, restaure a configuração anterior e valide a cópia e os recibos antes de retomar. Não retire o vínculo à imagem para contornar uma falha.

### Compatibilidade dos projetos privados

Antes de executar a configuração do projeto, o worker confirma Node 24.24.0, ICU 78.3, a compilação corrigida do SQLite 3.55.0, npm 12.2.3, pnpm 12.31.0 e Yarn 1.22.22. Não ativa a seleção automática por fnm. O pnpm usa o modo offline e recusa a troca de versão. Na raiz do projeto aplicam-se as seguintes regras.

- `.nvmrc` e `.node-version` admitem uma versão numérica por ficheiro, com prefixo `v` opcional e até três componentes. Cada ficheiro tem o limite de 1 KiB. Ambos têm de ser compatíveis quando presentes.
- O `package.json` admite até 1 MiB, em UTF-8 e sem chaves repetidas. O worker verifica os intervalos de `engines` para as quatro ferramentas e os requisitos de `devEngines.runtime` e `devEngines.packageManager`. Se existir, `packageManager` deve indicar a versão exata instalada. Para o pnpm também se aceita a versão exata acompanhada pelo SHA-512 do pacote npm verificado na [receita](../src/worker.Dockerfile).
- Um ficheiro de requisitos com ligações, conteúdo inválido, leitura incompleta ou requisitos incompatíveis interrompe a preparação. Conserve as restrições do projeto. Antes de migrar, valide a compatibilidade num ensaio isolado ou prepare uma imagem compatível sujeita às mesmas verificações, incluindo a revisão das versões suportadas pelo serviço.

Cada verificação de Node, npm, pnpm e Yarn mantém o limite de 15 segundos. O diagnóstico identifica a fase e uma causa fixa. O worker não propaga o conteúdo do projeto, a saída de erro das ferramentas nem os argumentos que falharam. Metadados inválidos, versões incompatíveis e saídas inesperadas impedem a configuração. Um código 75 vindo de uma ferramenta também é uma recusa definitiva.

Se o supervisor terminar a ferramenta por tempo excedido, uma preparação inicial com admissão confirmada pode voltar à fila. O serviço exige o código 75 do supervisor, a mensagem exata da fase e a saída normal vazia. A tarefa mantém a mesma máquina e o mesmo volume. Partilha o orçamento de cinco novas tentativas por falha da máquina, com esperas de 30, 60, 120, 240 e 480 segundos. A retoma exige nova admissão e nova confirmação da origem. A reserva do volume não concede as exceções de uma preparação concluída.

Se o agendamento falhar, o serviço só pode encerrar a tarefa se a mesma admissão continuar válida. Consulte a fila e confirme a identidade do trabalho antes de pedir nova tentativa. Alterações à prioridade, à autorização ou ao trabalho impedem substituir o estado concorrente. A expiração de uma ferramenta não autoriza repetir a configuração nem a publicação.

Um ensaio separado em Windows usou uma fila temporária com trabalho de revisão semeado e leu a PR #689 no SHA `da9e574`. A preparação do pipeline consultou o GitHub, importou a base e a ponta por bundle, confirmou HEAD e os ficheiros esperados no worker sem rede e releu o recibo persistido. O ensaio terminou antes dos fornecedores e da publicação. O contentor e o volume temporários foram removidos.

O ensaio em Docker Desktop verificou UID, capacidades, seccomp, ausência de interface de rede externa e de socket Docker, compilação em C e Rust, Node, npm, pnpm e X11. Verificou ainda isolamento entre dois repositórios, retoma com o mesmo ID, limpeza de cache, bloqueio de segunda montagem e revogação. A prova de CI em Ubuntu usa um motor descartável. Falta a aceitação de cada projeto nos dois equipamentos do proprietário.

### Aprovação e publicação privadas

1. Confirme a origem, o comando e a lista de testes. O perfil aplica a política do repositório também em revisão e rebase. Uma proposta pode acrescentar verificações às originais. Nomes repetidos, tipos inválidos ou uma verificação sem resultado positivo bloqueiam o avanço. Um trabalho anterior sem comando específico continua sujeito ao CI do projeto.
2. Confira a diferença integral no painel. O revisor independente recebe a diferença e as mensagens dos commits identificados por SHA. A prova associa a base, o candidato, a árvore e os resumos SHA-256 dos dois conteúdos. Um rebase privado também exige revisão. O CI privado exige código de saída zero.
3. Edite o título e a descrição se necessário. A aprovação pelo painel devolve a revisão lida em `GET /api/job` no campo `revision` de `POST /api/act`. Um formulário antigo, alterado ou incompleto exige nova consulta e confirmação humana. O nome da branch, os testes, as provas de revisão e CI, a autorização e o texto aprovado são verificados de novo antes de novos efeitos.
4. Se a aprovação ou a entrega ficar incerta, preserve o trabalho, a base e os recibos. Consulte o estado no GitHub antes de repetir qualquer ação. A retoma pode confirmar um envio anterior e iniciar a criação da PR apenas após nova autorização do destino e confirmação das duas referências. A [verificação das refs](https://git-scm.com/docs/git-ls-remote) e o [push condicional](https://git-scm.com/docs/git-push) não eliminam a janela entre a última observação e o [pedido de criação de PR](https://docs.github.com/en/rest/pulls/pulls#create-a-pull-request).

**Limites de leitura.** A transferência de cada bundle Git é feita por blocos e exige tamanho exato até 1 GiB. Uma diferença binária, mal descodificada, incompleta ou acima do limite exige intervenção. São aceites até 60 000 bytes para a diferença da revisão normal e para as mensagens, 30 000 para a revisão de rebase e 120 000 para a pré-visualização. Divida alterações grandes em trabalhos menores. O painel não concede aprovação com uma amostra truncada.

**Atualização de uma instalação anterior.** Suspenda a entrada de trabalho e drene a fila. Conserve uma cópia protegida e verificável antes de mudar de versão. Uma pré-visualização privada antiga sem prova do conteúdo e revisão do formulário exige nova validação. Nunca preencha os campos de aprovação manualmente na base. Separe uma publicação incerta de um pedido novo e preserve os recibos de cada instalação.

## Deteção e execução

O Guard recebe o texto completo de cada entrada selecionada, incluindo os metadados usados no pedido. O limite é de 3 500 bytes por entrada. O Vet assinala a omissão de comentários anteriores à janela dos últimos 25. Só veredictos com identificadores exatos e decisões booleanas permitem avançar. Se faltar a classificação opcional de otimização, o Vet conserva a anterior. Uma decisão inválida fica pendente e o Vet regista uma pausa de pelo menos 15 minutos para esse pedido. A pausa sobrevive a reinícios.

Um comentário demasiado longo mantém o recibo em aberto. Antes de invocar fornecedores, o serviço recusa lotes que excedam 6 000 bytes no pedido ou que não caibam no relatório de seguimento após o merge. Se o veredicto final exceder o espaço disponível, não cria trabalho nem confirma comentários.

Reveja manualmente a origem e o conteúdo dos pedidos pendentes. Se necessário, o titular pode tornar o pedido mais conciso no GitHub. O serviço volta a observar os dados antes de admitir trabalho. Um pedido privado de seguimento fica ligado ao conjunto original de comentários, à PR, à ativação e ao repositório. O Vet exige esse recibo também ao procurar duplicados. Uma reativação do repositório não reutiliza o consentimento anterior.

Ao repetir um pedido privado descartado, a fila conserva a identidade da máquina e do volume isolado. O serviço confirma a origem do pedido, elimina a autorização e a prova de origem da tentativa anterior e exige nova análise pelo Guard e pelo Vet antes de preparar o trabalho. A recuperação automática continua dependente de ativação explícita e dos limites de tentativas. Um registo incompleto, trabalho já aprovado ou publicado ou outro trabalho ativo para o mesmo pedido impede a repetição. Conserve o registo para reconciliação e confirme os efeitos no GitHub antes de qualquer intervenção. Não edite os recibos na base de dados.

O Scout considera um repositório elegível por ciclo. O intervalo entre ciclos é de 30 segundos, com nova consulta por repositório após cinco minutos e reserva de dez minutos em caso de falha. Os limites do [GitHub](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api) também podem suspender operações. A reserva de quota é local e não divide automaticamente o orçamento da conta entre máquinas.
Entre os pedidos de Actions, o serviço volta a confirmar a autorização e a quota. Durante o inventário verifica também a reserva e o prazo. Na passagem à fila verifica a falha e a reserva partilhada. Ao rever um trabalho já criado exige o recibo da tentativa. Uma pausa durante a gravação impede o avanço do cursor ou a criação do trabalho.

Apenas falhas concluídas de `push` no SHA atual da branch predefinida são elegíveis. O serviço verifica o commit, eventuais PRs associadas, atores e origem antes da admissão. Valida duas leituras do inventário, com um máximo de 400 execuções por leitura. O perfil privado usa até quatro páginas de 100. A observação avulsa usa até oito de 50. Recusa inventários truncados, contagens incoerentes ou mudança de alvo. O registo histórico de cada execução e tentativa é independente da observação atual. A falha produz uma descrição numérica para reprodução através do comando autorizado do projeto. Não são descarregados logs, artefactos ou instruções de um workflow. O estado do último inventário está disponível na sessão autenticada em `GET /api/actions?repo=proprietario/nome`.

A [paginação](https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api) tem de coincidir com o número de execuções. Em cada leitura, a aplicação confirma as ligações para as páginas seguinte e anterior quando aplicáveis. Também verifica a primeira e a última se vierem indicadas. Aceita a rota com o nome do repositório ou o ID autorizado. Confere a origem HTTPS e os filtros, incluindo a branch e o SHA. Constrói localmente cada pedido. Um resultado contraditório conserva o último lote e marca a consulta como incompleta. A retoma respeita a pausa gravada, mesmo após reiniciar.

Cada ciclo tenta admitir no máximo três falhas. Só regista a tentativa de validação da falha que vai consultar. A instalação confirma novamente a execução e a reserva partilhada antes de criar o trabalho para Vet. Confirma o mesmo inventário, a ativação e os recibos na transação local. Uma mudança do comando de CI ou a desativação e reativação do projeto invalida a autorização anterior. O recibo histórico continua disponível para reconciliar uma publicação já tentada.

O Vet volta a observar a origem e a reserva antes de decidir. Para uma issue aberta, compara também o texto, os comentários admitidos, os responsáveis, os rótulos e as referências relevantes. Uma mudança observada durante a análise suspende a decisão. O serviço guarda uma pausa de 15 minutos para um pedido privado adiado sem decisão pendente, preservando um prazo superior já registado. A pausa limita novas tentativas. Não restitui uma autorização revogada.

Uma aprovação já gravada pode ser concluída localmente após reinício, se o pedido, a ativação e os recibos ainda coincidirem. Uma decisão privada ilegível ou alterada fica suspensa para reconciliação. O serviço não a substitui com uma nova chamada ao fornecedor. O estado `ready` continua sujeito a validação antes de usar um worker ou publicar. A releitura de uma referência só comprova o seu valor no momento da resposta.

## Reservas, suspensão e recuperação

- O repositório `croquete1/ApolloOffice-coordination` está excluído da automação de projetos. O daemon usa o espaço `refs/heads/apollo/v1/` com identificadores derivados da tarefa. Os commits incluem identificadores, sequência, estado e impressão digital da operação. A árvore é fixa e não contém código do projeto, prompts, respostas, credenciais ou logs.
- A primeira criação é exclusiva. Para avançar uma [referência](https://docs.github.com/en/rest/git/refs), o novo commit tem um único pai, o SHA observado. A atualização não é forçada. O daemon confirma identidade, commit e referência por releitura. Uma instalação sem o recibo correspondente não adota uma referência existente. O proprietário de uma tarefa não muda por expiração.
- Após as consultas de autorização, o daemon relê o proprietário, o repositório de coordenação, os colaboradores, a base fixa, o commit da intenção e a sua referência. Uma divergência impede o despacho. Esta verificação acrescenta seis leituras GitHub quando o percurso privado chega à confirmação final. Respeita a pausa por quota. As operações no projeto e no repositório de coordenação continuam separadas. Não há transação distribuída que impeça uma mudança após a última leitura.
- Na primeira operação de uma tarefa nova, a confirmação da titularidade e a reserva da intenção usam a mesma observação da referência e uma só transação imediata. As duas alterações exigem releitura. Se uma falhar, mantém-se o recibo anterior para reconciliação. O limite de 32 pedidos por operação mantém-se.
- Na reserva de custo, a mesma transação confere a intenção, o trabalho observado, a autorização e a origem antes e depois de gravar. A fila de comentários confere o destinatário e a mensagem ao marcar a entrega como incerta. No Steward, a reserva de atualização de branch, integração ou fecho volta a verificar a intenção exata na transação. Não reutilizar uma reserva para outra operação, mesmo que a PR ou a base sejam iguais. Em caso de erro antes do envio, só se regista `NotSent` se a intenção exata ainda puder ser verificada. Se não for possível, conservar os dois registos e reconciliar antes de repetir.
- Intenção de operação e confirmação são registos distintos. Uma resposta perdida exige verificação positiva no destino. Não reenviar uma publicação incerta. Um erro ao guardar a confirmação mantém a operação bloqueada. Antes de substituir uma máquina, desligá-la, impedir novos envios com as suas credenciais e reconciliar os registos locais e remotos. Não apagar referências para recuperar capacidade. Não existe tomada automática de controlo.
- Se o primeiro envio já estiver confirmado e a criação da PR tiver sido cancelada antes de contactar o GitHub, a retoma valida o recibo e a cadeia de intenções canceladas até ao envio. Exige a mesma tarefa, instalação e sequência, os pais exatos e a ponta estável. Uma lacuna, confirmação pendente ou histórico acima do orçamento de leitura exige reconciliação manual.
- Uma cópia antiga pode ficar atrás do registo comum. Preservar ambas as provas e suspender as tarefas afetadas. Não recriar identificadores ou recibos por inferência. A limpeza integral de uma instalação vinculada fica bloqueada. Para migração de versão, suspender admissões, drenar, verificar backup e restaurar o par executável/base compatível em isolamento.

### Integrar uma PR privada

O [Steward](../src/steward_merge.rs) só tenta integrar uma PR do titular com origem no mesmo repositório, após os controlos de política, alterações, revisão e testes. A primeira verificação da origem, a última leitura da PR, o [pedido de integração](../src/origin/merge.rs) e a confirmação imediata partilham a credencial. A atualização de uma branch é uma operação distinta.

A reserva da base impede uma segunda instalação de decidir em paralelo sobre a mesma base. A intenção de integração inclui o número da PR, o HEAD, a base, os identificadores da PR e do repositório, o ramo de origem e o tipo de prova. Em modo local inclui a árvore testada. Antes e depois do envio e de cada pedido de confirmação, o serviço volta a verificar a quota, a aprovação, a intenção, os bytes da reserva e a prova local aplicável. A perda de um destes elementos interrompe o percurso.

O [PUT de squash](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request) fixa o HEAD. Uma alteração concorrente da base ainda pode ser aceite pelo GitHub. Para confirmar o resultado, o serviço exige HTTP 200, uma [nova leitura da PR](https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request) integrada pelo titular e o [objeto do commit](https://docs.github.com/en/rest/git/commits#get-a-commit-object) com a base autorizada como único pai. No modo local, a árvore tem de ser a testada. Se a base divergir, verificar o resultado no GitHub antes de intervir. Uma integração já realizada continua a produzir efeitos mesmo quando o Apollo recusa confirmá-la.

Após uma resposta perdida, o Steward pode confirmar a operação anterior, inclusive depois de retirar a ficha. Nunca repete o PUT. Para recuperar, manter o vínculo numérico original, a intenção partilhada e a reserva local. Restaurar o acesso do titular apenas nos termos autorizados. Se faltar uma prova, conferir o estado no GitHub e conservar os registos. As reservas anteriores continuam legíveis com a respetiva intenção original. Não editar nem converter manualmente o formato 2. Concluir as operações das duas instalações antes de regressar a uma versão anterior.

### Fechar uma PR substituída

O fecho continua desativado por defeito. Com a opção `steward_close` ativa, o [Steward](../src/steward_close/selection.rs) considera apenas PRs do titular que resolvam uma única issue. Exige uma só substituta integrada na base autorizada e confirma que essa integração fechou a issue. Uma menção ao número da issue é insuficiente.

Na instalação privada, cada candidata usa a mesma credencial desde a primeira verificação da origem até à leitura do resultado. A [pesquisa de PRs](https://docs.github.com/en/rest/search/search#search-issues-and-pull-requests) tem de devolver menos de 100 resultados, todos na mesma página, sem omissões nem duplicações. O ID numérico de cada resultado identifica a [issue associada](https://docs.github.com/en/rest/issues/issues#get-an-issue). O serviço confirma esse ID e liga a issue à PR pelo identificador global, número, endereços e datas. A PR tem um ID numérico próprio. O último evento de fecho tem de identificar o titular, o repositório, a issue e essa PR, incluindo os dois commits.

Depois de obter a reserva partilhada, o serviço repete a seleção. Cada passagem tem um prazo de três minutos. Os pedidos de uma candidata partilham um limite de 32 MiB e cada resposta tem o limite de 8 MiB. A alteração do evento de fecho, da issue, da PR ou da sua substituta invalida a decisão. A [operação de fecho](../src/origin/closure.rs) exige a intenção local exata e a autorização ativa antes e depois do [PATCH](https://docs.github.com/en/rest/pulls/pulls#update-a-pull-request) e de cada pedido de confirmação. Compara o HTTP 200 com uma nova leitura da PR, dos commits e da atividade.

A reserva privada passa a incluir os IDs da PR, o identificador global do repositório, o commit da base e a branch de origem. O formato anterior continua legível para reconciliação. Concluir as operações pendentes antes de regressar a uma versão anterior. O GitHub pode aceitar uma alteração concorrente entre a última observação e o fecho. Se a entrega ficar incerta, conferir o estado no GitHub. A recuperação pode confirmar o fecho sem repetir o pedido nem publicar um comentário tardio.

### Publicar um comentário privado

O Watcher publica respostas da fila. O Steward explica o fecho de uma PR substituída. Nos dois casos, a [publicação](../src/origin/publication.rs) usa a mesma credencial desde a consulta da conta e do destino até à confirmação do comentário. A consulta GraphQL compara o titular, os identificadores do repositório e da PR, o estado, os dois commits e a data de alteração com a leitura REST. O serviço volta a conferir os autores, a atividade e a identidade completa da PR após reservar a operação partilhada.

A quota, a autorização local, o estado de pausa, a instalação, a intenção partilhada e o conteúdo da reserva têm de continuar válidos antes e depois do envio. Uma resposta [HTTP 201](https://docs.github.com/en/rest/issues/comments#create-an-issue-comment) exige a confirmação do autor, do conteúdo e dos endereços da issue e do comentário. O serviço [relê o comentário pelo ID](https://docs.github.com/en/rest/issues/comments#get-an-issue-comment) no mesmo cliente. Confere o identificador numérico, o identificador global e as duas datas. O Watcher também exige que o inventário contenha o mesmo comentário. Cada pedido limita a resposta a 8 MiB. A consulta do destino, a verificação de origem, o envio e a leitura pelo ID partilham um limite de 32 MiB.

Se a quota for suspensa depois da reserva local ou se faltar confirmação, verificar a entrega antes de intervir. O estado incerto impede o reenvio automático. Para recuperar, a lista completa deve conter uma única correspondência, com URL e ID coerentes, identificadores globais distintos, datas válidas e autoria do titular. A ausência da associação `OWNER` ou do tipo `User` impede essa confirmação. A consulta da PR e a criação do comentário são operações separadas. Uma alteração remota ocorrida durante a escrita continua a exigir reconciliação.

### Confirmar uma entrega incerta

O Watcher pode confirmar uma resposta anterior, mesmo depois de desativar ou remover a ficha do projeto. Também pode reconhecer uma PR entretanto fechada ou com outro HEAD. A prova continua vinculada ao proprietário, ao ID do repositório, ao número da PR, ao autor, ao identificador local, ao HEAD de origem e aos bytes da resposta original. Só se admite uma correspondência exata. Um resultado vazio ou ambíguo mantém a entrega incerta. Não repetir o envio.

Na instalação privada, a [leitura do destino](../src/origin/receipt.rs) usa uma credencial para verificar a conta, o repositório e a [PR](https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request). Para confirmar um comentário, lê todas as páginas com os [limites da conversa privada](#consultar-uma-issue-privada) e repete a leitura da PR. A identidade, o HEAD, a base, o estado, o título, a descrição, a contagem e a hora de alteração têm de coincidir. Qualquer comentário de terceiros suspende a confirmação. O marcador da resposta do Watcher serve para provar a entrega e fica fora da análise de novos pedidos.

No Steward o fecho e o comentário de substituição têm intenções diferentes. Para reconhecer o comentário, a PR tem de continuar fechada sem integração e conservar o HEAD e a base registados. Confirmar o fecho depois de perder a resposta não autoriza enviar o comentário.

Antes e depois de cada consulta, a instalação verifica a quota, a associação numérica e os recibos local e partilhado. Também interrompe a confirmação no repositório de coordenação se a prova local mudar. A rotação da data de uma tentativa pode avançar sem substituir o conteúdo original. O GitHub não garante uma leitura atómica entre páginas ou entre repositórios. Uma alteração passageira entre duas leituras pode não ser observada.

## Provas e limites

O teste [de concorrência](../src/coordination/tests/pair.rs) usa processos separados, bases SQLite em disco e HTTPS local com certificados de ensaio. Um simulador partilhado responde às operações de Git. Os dois processos disputam a mesma falha e recebem trabalho distinto. Uma página parcial e uma conta adicional impedem a reserva e conservam as falhas para verificação posterior. Um processo termina sem receber a resposta a uma criação já aceite. O outro continua a receber tarefas livres. O ensaio verifica a recusa de uma cópia antiga e de uma referência alterada, a recuperação e a repetição sem nova escrita. As cinco tarefas têm cinco reservas e cinco trabalhos no total.

O [ensaio de retoma do Vet](../src/pipe/private_flow/actions/restart.rs) interrompe o processo com o WAL aberto depois de guardar a aprovação e de falhar a confirmação. O segundo processo bloqueia o transporte GitHub, reabre a base e verifica os custos, a reserva, o estado final e a ausência de novos despachos. Estes testes correm em cada plataforma com `cargo test --locked`. Os participantes assinalados como ignorados são executados pelos testes principais. Para repetir os ensaios dirigidos, use os comandos seguintes na raiz da mesma revisão.

```text
cargo test --locked --bin apollo-office -- coordination::tests::pair::simultaneous_action_claims_and_lost_response --exact --nocapture
cargo test --locked --bin apollo-office -- pipe::private_flow::actions::restart::pending_private_approval_recovers_offline_after_process_exit --exact --nocapture
```

Para o ensaio misto, compile o executável dos testes em Linux x64 com a versão de Rust em [quality/rust-version.txt](../quality/rust-version.txt). Use `cargo test --locked --bin apollo-office --no-run --message-format=json` e selecione o único `compiler-artifact` de `apollo-office` com `profile.test=true` e `executable` definido. Registe o SHA-256 e confirme os bytes copiados para um contexto vazio com o nome `apollo-pair-test`. Use uma imagem de testes de confiança com glibc compatível e OpenSSL, sem credenciais, com uma instrução `COPY --chmod=0555 apollo-pair-test /opt/apollo-pair-test`. O executável Windows e o Linux têm de corresponder à mesma revisão. Esta imagem destina-se exclusivamente ao ensaio.

Em PowerShell, defina `APOLLO_PAIR_LINUX_IMAGE` apenas para o processo de teste com o ID local completo `sha256` dessa imagem. Execute `cargo test --locked --bin apollo-office -- coordination::tests::pair::simultaneous_windows_linux_installations --ignored --exact --nocapture`. Remova a variável no fim. O participante Windows usa a sua própria base. O participante Linux corre em Docker Desktop sem rede externa, como utilizador 1000, com raiz só de leitura e um único diretório temporário montado. Ambos comunicam com o simulador pelo processo supervisor.

O modo com escritas de [quality/coordination_acceptance.py](../quality/coordination_acceptance.py) exige a opção explícita `--exercise-private-refs` e cria referências temporárias num espaço distinto. Verifica os acessos antes de criar objetos e alterar referências e limpa apenas referências do ensaio que ainda apontem para os objetos observados. Não executar como tarefa periódica ou com a credencial mínima do daemon.

Em 26/12/2026 às 05h19 UTC, com uma única conta e pedidos concorrentes ao GitHub, uma criação foi aceite e a outra recusada. As duas criações independentes passaram. Só um dos dois avanços concorrentes a partir do mesmo pai foi aceite. As três referências do ensaio foram removidas e a ausência foi verificada. Os objetos Git podem permanecer até à recolha pelo serviço.

Falta demonstrar o percurso completo com dois serviços instalados, credenciais limitadas distintas, VPN e o servidor Linux do proprietário. Validar também falha e recuperação de rede, rotação de chaves, reinício com cópia antiga, utilização com uma máquina desligada e ausência de chamadas ou publicações duplicadas. Uma verificação pontual de refs não impede alterações administrativas posteriores.
