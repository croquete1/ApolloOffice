# Operar duas instalações privadas

O perfil privado exige autorização individual para cada repositório, consulta de Actions por saída e coordenação pelo GitHub. Este guia serve para ensaios isolados. A entrada em produção continua sujeita ao [plano aprovado](plano-producao-apollo.md).

## Base de dados do serviço

Compilar a partir da raiz do checkout com `cargo build --release --locked` e manter [.cargo/config.toml](../.cargo/config.toml). Utilizar a mesma configuração para os testes e o executável de recuperação. Uma compilação diferente pode concluir a ligação do executável e ser recusada ao abrir a base. Confirmar com `cargo test --locked db::security`, `cargo test --locked upd::` e o teste de arranque em dados descartáveis.

O daemon passou a rusqlite 0.44 com [SQLite 3.55.0](https://sqlite.org/releaselog/3_55_0.html). O esquema do Apollo Office usa tabelas, JSON, triggers e WAL. Não requer índices FTS ou extensões carregáveis. A compilação omite estas capacidades, incluindo o módulo abrangido pelas duas correções posteriores de [FTS5](https://github.com/sqlite/sqlite/commit/2f98790dd224128726c92a5771334d50fbab5f3a) e [leitura de índices](https://github.com/sqlite/sqlite/commit/2e21a28e8d6f579abceae3e995797a866e83356e). A [configuração defensiva](https://sqlite.org/security.html) também se aplica à verificação das cópias e à reserva de escrita durante atualizações. O [worker](worker-security.md) conserva FTS com as correções próprias para os projetos que o utilizam.

Antes da atualização, suspender admissões, drenar e verificar uma cópia consistente do par executável/base. O diretório de dados em Linux pode apontar para um volume dedicado da conta do serviço. O daemon resolve a raiz antes de adquirir os bloqueios, exige modo 0700 e rejeita ficheiros de bloqueio e bases com ligações simbólicas ou físicas adicionais. Uma instalação antiga que usa um diretório partilhado deve ser migrada para um diretório privado em isolamento. Não reutilizar uma base personalizada com tabelas virtuais, extensões ou identificadores tratados como literais. Ensaiar a abertura e a reversão numa cópia isolada e manter o original até confirmar o sucesso. A remoção segura de registos SQLite não elimina cópias, snapshots ou ficheiros WAL antigos. Proteger o volume e as cópias separadamente.

## Identidade e credenciais

1. Usar contas locais de serviço distintas em Windows e Linux. Cada sistema mantém o seu diretório de dados, SQLite, chaveiro, fila, cache e motor Linux. Nunca copiar a base entre instalações ativas. Verificar a conta autenticada em `gh` para github.com e limitar o seu acesso aos projetos aprovados. A autorização individual no Apollo Office continua obrigatória.
2. Em cada máquina gerar um identificador independente com `python -c "import secrets; print(secrets.token_hex(16))"`. Definir `APOLLO_OFFICE_PRIVATE_INSTALLATION` com estes 32 caracteres hexadecimais minúsculos. Não reutilizar o mesmo valor em duas máquinas. A base fica vinculada a esse valor. Uma configuração ausente ou diferente impede o arranque da base vinculada.
3. Para a coordenação, usar um token fine-grained diferente por instalação, exclusivo do repositório privado de controlo. Limitar a [Contents com escrita](https://docs.github.com/en/rest/git/commits) e metadados necessários. Guardar a validade, identificação e data de rotação no inventário do proprietário. O token de trabalho usado pelo `gh` tem de ser diferente. Para leitura de [execuções](https://docs.github.com/en/rest/actions/workflow-runs) precisa de Actions com leitura. As operações de projeto requerem as permissões das funcionalidades efetivamente autorizadas. Não atribuir administração ao daemon.
4. Em Windows, criar uma credencial genérica no Gestor de Credenciais da conta do serviço. Usar o destino `ApolloOffice/coordination/<identificador>`, o identificador como utilizador e o token como palavra-passe. Deixar `APOLLO_OFFICE_COORDINATION_TOKEN_FILE` por definir. Em Linux, indicar nessa variável o caminho absoluto canónico de um ficheiro regular da conta de serviço com modo 0400 ou 0600. Manter o diretório reservado à conta e fora de pastas partilhadas, volumes de trabalho e backups de projeto. O leitor recusa ligações simbólicas, múltiplas ligações físicas, FIFOs e outros proprietários. Nunca colocar o valor de um token em argumentos, configuração do repositório ou logs.
5. Manter `APOLLO_OFFICE_INBOUND_REPORTS` ausente ou a zero. O perfil ativa a consulta de Actions automaticamente e rejeita a desativação por `APOLLO_OFFICE_ACTIONS_POLL=0`. Fora do perfil, `APOLLO_OFFICE_ACTIONS_POLL=1` permite ensaiar apenas a observação. Não concede direito de criar trabalhos. O perfil de produção não recebe relatórios.
6. Antes de ativar, verificar que o repositório de controlo é privado, sem colaboradores adicionais, workflows ativos, regras que impeçam as reservas ou automação de terceiros. O daemon verifica conta, ID do repositório, visibilidade, permissões, ramo principal e raiz fixada. A credencial mínima não comprova sozinha a configuração de administração, a exclusividade dos tokens ou a separação física das duas máquinas.

## Painel local e HTTPS pela VPN

O acesso local continua em loopback. Na primeira vinculação ao perfil privado, todos os códigos e sessões anteriores são revogados na transação que regista a instalação. Para voltar a entrar, correr `apollo-office login-link` na conta do serviço e abrir o endereço local no prazo de dez minutos. O arranque privado deixou de escrever um código no log. O acesso remoto é opcional e vem desligado. Deixar todas as variáveis `APOLLO_OFFICE_VPN_*` ausentes para operar apenas em loopback.

### Sessões locais e conta Google

O uso de Google é opcional e continua limitado ao acesso local. Se o proprietário já configurou `APOLLO_OFFICE_GOOGLE_ID` e `APOLLO_OFFICE_GOOGLE_SECRET`, usar o endereço `127.0.0.1` emitido por `login-link`, que corresponde à origem do callback registado. Iniciar e concluir o fluxo no mesmo navegador, um pedido de cada vez. A [verificação do estado e PKCE](https://developers.google.com/identity/openid-connect/openid-connect) é acompanhada por um cookie temporário exclusivo do callback. A associação também exige a sessão original ativa. O serviço recusa uma resposta após revogação, substituição de conta ou expiração. O contacto com os dois serviços de identidade usa HTTPS direto sem seguir redirecionamentos. Não enviar credenciais ao servidor de ensaio.

Para mudar de conta, desligar primeiro a existente. Desligar o Google termina todas as sessões e invalida códigos pendentes porque as bases antigas não distinguem sessões criadas por essa via. Voltar a entrar por `login-link`. Quando existir uma sessão remota, emitir outro código com `vpn-login`. Um pedido rejeitado não confirma a alteração da conta. Rever a configuração local, o estado do serviço e o certificado antes de repetir.

### Preparar a rede

O primeiro perfil suportado é WireGuard com IPv4. Reservar uma interface dedicada por instalação. Usar IPs únicos e atribuir a cada dispositivo cliente o seu próprio endereço de origem /32 nas regras do WireGuard. Não usar NAT entre os clientes e o serviço. Restringir a firewall a TCP na interface, endereço, porta e origens individuais autorizadas. Bloquear a mesma porta em todas as outras interfaces. Não ativar encaminhamentos de portas, proxy ou acesso HTTP pela rede. As verificações do programa não configuram a firewall.

Em Linux, instalar iproute2 do sistema. O serviço confirma o tipo e o endereço da interface, vincula o socket ao dispositivo com [SO_BINDTODEVICE](https://man7.org/linux/man-pages/man7/socket.7.html) e recusa o arranque se o sistema não o permitir. Em Windows, usar o adaptador [WireGuard Tunnel](https://git.zx2c4.com/wireguard-nt/tree/driver/wireguard.inf), com o modelo [strong host](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_ipinterface_row) e encaminhamento IPv4 desligado em todas as interfaces. O serviço valida o adaptador, o endereço e a rota para cada cliente. Se outra funcionalidade exigir encaminhamento, separar o serviço dessa configuração antes de habilitar o painel. Não conceder privilégios de administrador ao daemon.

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

Em Windows, guardar a chave PKCS#8 DER em Base64, numa única linha, como palavra-passe de uma credencial genérica da conta de serviço. Usar o destino `ApolloOffice/vpn-key/<identificador>` e o mesmo identificador como utilizador. Uma chave ECDSA P-256 cabe no limite de 1280 caracteres. Nunca passar chaves em argumentos, variáveis de ambiente ou repositórios. Proteger os diretórios de certificados, dados, cópias e configuração contra escrita por outras contas. Usar chaves diferentes em cada instalação. A configuração parcial, uma chave incompatível, a falta de confiança na cadeia ou uma interface inválida impedem o arranque. O serviço usa TLS 1.3. Não desativar validação do certificado no navegador.

### Aceder e testar a recuperação

1. Com o serviço ativo e a VPN ligada, executar localmente `apollo-office vpn-login --peer 10.88.0.2`, com a mesma conta, diretório de dados e configuração. Abrir `https://10.88.0.1:8443/auth/vpn` no navegador desse dispositivo. Introduzir o código uma única vez no formulário, dentro de cinco minutos. Não o incluir no URL. A emissão confirma a configuração e a identidade na base. Confirmar a disponibilidade da ligação separadamente.
2. Confirmar o painel e as atualizações em tempo real. O cookie seguro está limitado à instalação, endereço, porta e IP do cliente, com validade máxima de uma hora. Um código ou cookie local não funciona pela VPN. O transporte remoto exclui a API de automação, a emissão de tokens, os handlers internos e o login Google. As operações de escrita e [WebSocket](https://cheatsheetseries.owasp.org/cheatsheets/WebSocket_Security_Cheat_Sheet.html) exigem a origem exata.
3. Ensaiar a recusa a partir da LAN, da Internet e de outro cliente da VPN. Verificar a recusa após expiração, reutilização e encerramento de sessões. Sair de todos os dispositivos revoga sessões e códigos, incluindo os locais. Uma falha de persistência é comunicada e exige nova tentativa.
4. Interromper a interface do serviço. Confirmar o fecho do acesso remoto, a manutenção do acesso local e a ausência de novas atualizações no WebSocket. A monitorização periódica não substitui a firewall. Verificar o túnel e os certificados antes de reiniciar o serviço. Cada reinício invalida as sessões e códigos VPN. Ao rodar ou revogar a chave, fechar o acesso na firewall, parar o serviço após drenar, substituir a credencial e a cadeia e repetir os ensaios.
5. Conservar, por sistema, a versão do binário, os resultados de conectividade, o estado da firewall e as horas das provas sem registar códigos, cookies ou chaves. A suite de transporte usa TLS real em loopback e dados de interface de ensaio. A aceitação em duas redes reais continua em aberto.

## Deteção e execução

O Scout considera um repositório elegível por ciclo. O intervalo entre ciclos é de 30 segundos, com nova consulta por repositório após cinco minutos e reserva de dez minutos em caso de falha. Os limites do [GitHub](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api) também podem suspender operações. A reserva de quota é local e não divide automaticamente o orçamento da conta entre máquinas.

Apenas falhas concluídas de `push` no SHA atual da branch predefinida são elegíveis. O serviço verifica o commit, eventuais PRs associadas, atores e origem antes da admissão. Valida duas leituras do inventário, no máximo oito páginas de 50 execuções. Recusa inventários truncados, contagens incoerentes ou mudança de alvo. O registo histórico de cada execução e tentativa é independente da observação atual. A falha produz uma descrição numérica para reprodução através do comando autorizado do projeto. Não são descarregados logs, artefactos ou instruções de um workflow. O estado do último inventário está disponível na sessão autenticada em `GET /api/actions?repo=proprietario/nome`.

Depois de obter a reserva, a instalação volta a confirmar a falha antes de criar o trabalho para Vet. Uma tentativa superada não autoriza novo trabalho. Uma publicação já tentada pode ser verificada pelo recibo anterior. Um envio novo continua dependente de autorização atual.

## Reservas, suspensão e recuperação

- O repositório `croquete1/ApolloOffice-coordination` está excluído da automação de projetos. O daemon usa o espaço `refs/heads/apollo/v1/` com identificadores derivados da tarefa. Os commits incluem identificadores, sequência, estado e impressão digital da operação. A árvore é fixa e não contém código do projeto, prompts, respostas, credenciais ou logs.
- A primeira criação é exclusiva. Para avançar uma [referência](https://docs.github.com/en/rest/git/refs), o novo commit tem um único pai, o SHA observado. A atualização não é forçada. O daemon confirma identidade, commit e referência por releitura. Uma instalação sem o recibo correspondente não adota uma referência existente. O proprietário de uma tarefa não muda por expiração.
- Intenção de operação e confirmação são registos distintos. Uma resposta perdida exige verificação positiva no destino. Não reenviar uma publicação incerta. Um erro ao guardar a confirmação mantém a operação bloqueada. Antes de substituir uma máquina, desligá-la, impedir novos envios com as suas credenciais e reconciliar os registos locais e remotos. Não apagar referências para recuperar capacidade. Não existe tomada automática de controlo.
- Uma cópia antiga pode ficar atrás do registo comum. Preservar ambas as provas e suspender as tarefas afetadas. Não recriar identificadores ou recibos por inferência. A limpeza integral de uma instalação vinculada fica bloqueada. Para migração de versão, suspender admissões, drenar, verificar backup e restaurar o par executável/base compatível em isolamento.

## Provas e limites

Os testes Rust exercitam duas bases e transporte Git simulado, com perda de confirmação, recusa por concorrência e disparos de triggers SQLite. O ensaio separado em [quality/coordination_acceptance.py](../quality/coordination_acceptance.py) exige uma opção explícita e cria referências temporárias num espaço distinto. Verifica a configuração de Actions e limpa apenas referências do ensaio que ainda apontem para os objetos observados. Não executar como tarefa periódica ou com a credencial mínima do daemon.

Em 26/12/2026 às 05h19 UTC, com uma única conta e pedidos concorrentes ao GitHub, uma criação foi aceite e a outra recusada. As duas criações independentes passaram. Só um dos dois avanços concorrentes a partir do mesmo pai foi aceite. As três referências do ensaio foram removidas e a ausência foi verificada. Os objetos Git podem permanecer até à recolha pelo serviço.

Falta demonstrar o percurso completo com dois serviços instalados, credenciais limitadas distintas, VPN e o servidor Linux do proprietário. Validar também falha e recuperação de rede, rotação de chaves, reinício com cópia antiga, utilização com uma máquina desligada e ausência de chamadas ou publicações duplicadas. Uma verificação pontual de refs não impede alterações administrativas posteriores.
