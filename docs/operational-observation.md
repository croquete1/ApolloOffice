# Recolha operacional P4.3

Executar apenas num host Linux autorizado, com o daemon já instalado e em funcionamento,
o PID e SHA selecionados independentemente e o manifesto assinado correspondente.
O comando é somente leitura; não instala, não inicia agentes, não altera quotas nem publica releases.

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
O diretório de saída tem de ser novo; contém apenas `samples.jsonl` sanitizado e, se
a leitura e análise terminarem, `report.json` com hash SHA-256, referência assinada
esperada, métricas e verificações de cobertura. Uma interrupção conserva amostras
parciais; não retomar no mesmo diretório. Exit 0: verificações de cobertura satisfeitas;
1: relatório válido mas cobertura insuficiente; 2: erro; 130: interrupção.
Um relatório não autentica o ficheiro offline, não prova uptime contínuo, não mede
HTTP GitHub real, não autoriza produção nem fecha P4 por si só. Verificar os resultados,
as lacunas de recolha e o contexto de carga antes de reconciliar a checklist.
