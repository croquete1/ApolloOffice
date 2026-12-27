# Recolha operacional P4.3

Executar apenas num host Linux autorizado, com o daemon já instalado e em funcionamento,
o PID e SHA selecionados independentemente e o manifesto assinado correspondente.
O comando é somente leitura; não instala, não inicia agentes, não altera quotas nem publica releases.

## Verificação prévia

Antes de reservar a pasta, execute o comando abaixo substituindo a linha
`--output ./apollo-evidence-session` por `--preflight`. Use o mesmo host,
porta, intervalo, identidade e referência assinada em ambas as execuções.
Introduza o token apenas no terminal protegido.

O preflight faz no máximo duas leituras verificadas, com uma pausa de dez
segundos antes da segunda. Termina cedo se a primeira leitura falhar ou
não cumprir os requisitos. Não cria ficheiros. O JSON apresenta `checks`,
`ready` e `read_outcomes` na ordem das tentativas.

| Resultado da leitura | O que verificar |
| --- | --- |
| `ok` | Consulte também os indicadores de identidade, relógio e contadores. |
| `authentication_lost` | Verifique a sessão local antes de tentar novamente. |
| `http_error` | Verifique a disponibilidade do serviço na porta selecionada. |
| `response_too_large` | A dimensão declarada ou lida ultrapassa o limite de 8 MiB. |
| `unavailable` | Verifique o processo, a referência e a validade da resposta. |

O código 0 indica prontidão nesse instante. O código 1 indica verificações
insuficientes. O código 2 indica erro de configuração ou execução. O código
130 indica interrupção. Só a recolha completa permite avaliar a cobertura.

## Recolha de 24 horas

```bash
python3 quality/operational_run.py \
  --output ./apollo-evidence-session \
  --port PORTA --peer-pid PID \
  --peer-metadata /caminho/metadata \
  --peer-public-key CHAVE_PUBLICA_INDEPENDENTE \
  --peer-asset apollo-office-linux-x64 \
  --peer-version VERSAO --peer-source-commit SHA_GIT
```

O token local existente é pedido no terminal sem eco. A duração é fixa: 86400 segundos.
Use um diretório privado em Linux, num sistema de ficheiros que suporte ligações
físicas e sincronização de diretórios. A publicação recusa nomes finais ou
temporários já ocupados. Se falhar, preserve a pasta para diagnóstico e escolha
outra para a próxima recolha. Não modifique ficheiros durante a operação.

O diretório de saída tem de ser novo; contém apenas `samples.jsonl` sanitizado e, se
a leitura e análise terminarem, `report.json` com hash SHA-256, referência assinada
esperada, métricas e verificações de cobertura. Uma interrupção conserva amostras
parciais; não retomar no mesmo diretório. Exit 0: verificações de cobertura satisfeitas;
1: relatório válido mas cobertura insuficiente; 2: erro; 130: interrupção.
Um relatório não autentica o ficheiro offline, não prova uptime contínuo, não mede
HTTP GitHub real, não autoriza produção nem fecha P4 por si só. Verificar os resultados,
as lacunas de recolha e o contexto de carga antes de reconciliar a checklist.

## Verificação independente e durações das fases

Depois da recolha, validar o bundle num ambiente de análise autorizado, usando
o manifesto assinado, chave pública e SHA selecionados independentemente:

```bash
python3 quality/operational_verify.py \
  --bundle ./apollo-evidence-session \
  --metadata /caminho/metadata --public-key CHAVE_PUBLICA_INDEPENDENTE \
  --asset apollo-office-linux-x64 --version VERSAO --source-commit SHA_GIT
```

O verificador recalcula o hash dos bytes efetivamente analisados, métricas e
verificações de cobertura; rejeita divergências e identidade inesperada. Exit
0: cobertura reproduzida; 1: cobertura insuficiente; 2: evidência inválida.
Não autentica retroativamente os samples nem prova que o relatório não foi
fabricado integralmente; o manifesto autentica a referência do executável.

Para exigir estabilidade nas observações, acrescente `--require-stable-observation`.
O código 0 passa a exigir também todas as verificações de `observed_stability`,
incluindo progressão do relógio da origem, versão esperada, geração única e
contadores comparáveis. O código 1 inclui falhas destes critérios. A estabilidade
das amostras não demonstra funcionamento contínuo entre leituras.

Opcionalmente, acrescentar `--phase-snapshot /caminho/backup.sqlite` (cópia
SQLite autónoma e descartável, criada pelo operador, nunca o DB em produção).
A cópia tem de estar fechada, sem ficheiros auxiliares WAL/SHM/journal e em
formato rollback-journal. Uma cópia criada pela API SQLite backup pode
conservar o cabeçalho WAL, mesmo depois de fechada. Para preparar uma nova
cópia sem modificar o backup original, num ambiente de análise autorizado:

```bash
python3 quality/prepare_phase_snapshot.py \
  --source /caminho/backup-fechado.sqlite \
  --output ./apollo-phase-copy
```

Use uma cópia regular independente, sem ligações simbólicas no nome do ficheiro
nem nomes adicionais ligados ao mesmo ficheiro. Mantenha a pasta de destino
privada e sem outros escritores. A publicação requer suporte a ligações físicas,
recusa um destino ocupado e sincroniza o diretório em POSIX. Após o código de
saída 0, use `--phase-snapshot ./apollo-phase-copy/snapshot.sqlite`.
O comando copia a origem para um diretório novo sem a abrir através de SQLite.
Converte a cópia para `journal_mode=DELETE` e valida as colunas, os índices
e as relações por `integrity_check` e `foreign_key_check`. A leitura isolada
e a verificação do relatório repetem os dois controlos na transação do resumo.
Reserve espaço para uma cópia adicional. Em caso de erro, descarte a pasta
incompleta. Não reutilize nem abra `.snapshot.pending`.
Não utilizar o DB live como origem, mesmo se não existirem sidecars. A
verificação de identidade não constitui isolamento contra um escritor concorrente.
O verificador só calcula durações de intervalos fechados quando há cobertura
completa e offsets relógio UTC/monotónico conhecidos com dispersão até 2 s.
Usa a intersecção das janelas estimadas, não presume sincronização contínua
do relógio. O snapshot não é automaticamente associado ao daemon observado;
a proveniência e representatividade da carga exigem revisão humana. O output
agregado não inclui nomes de repos, texto de jobs ou credenciais.
