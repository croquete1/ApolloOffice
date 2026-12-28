# Aceitação local complementar

O [programa](../quality/local_acceptance.py) executa perfis selecionados, sem GitHub Actions, sem publicar estados e sem alterar proteções. A lista de perfis não identifica as exclusões de outro executor. Para essa comparação, guardar a configuração e o relatório detalhado do executor junto da prova.

## Preparação

Usar uma cópia limpa e descartável do código revisto, sem segredos, com Python 3.11 ou superior. Obter o SHA completo do pedido autorizado por um canal independente. Passá-lo em `EXPECTED_SHA`. O programa verifica o HEAD e recusa alterações locais. Não reutilizar diretórios ignorados, caches de origem desconhecida ou um ambiente com credenciais. A pasta de provas deve ser privada e externa ao checkout.

| Perfil | Ambiente e prova |
| --- | --- |
| chromium | Chrome ou Chromium em PATH ou CHROME_BIN. Corre o ensaio da interface e valida as capturas desktop e móvel. Usar ambiente isolado, dado que a fixture existente desativa a sandbox do navegador. |
| firefox | Linux sem privilégios, Rust e Cargo na versão indicada em quality/rust-version.txt, Firefox e certutil de libnss3-tools. Exige o marcador do teste TLS e perda de túnel. |
| docker | VM Linux descartável dedicada, daemon Docker local limpo, BuildKit, ferramentas Rust, acesso às fontes, imagens e bases de avisos previstas no workflow. Acesso ao socket Docker equivale a controlo da máquina. |
| ssh | VM Linux descartável, utilizador sem privilégios, sudo não interativo para o ensaio, OpenSSH cliente e servidor, util-linux e iproute2. Usa os namespaces e as chaves temporárias do ensaio existente. |

## Execução

Na VM descartável, depois de verificar a origem do código e das dependências, executar a partir da raiz do repositório. O diretório de provas deve pertencer ao utilizador do ensaio.

```sh
python3 quality/local_acceptance.py --sha "${EXPECTED_SHA:?}" \
  --evidence "$HOME/apollo-evidence" \
  --profile chromium --profile firefox --profile docker --profile ssh \
  --disposable-vm
```

Para dividir a execução por máquinas, passar apenas os perfis pretendidos. Docker e SSH exigem confirmação explícita da VM descartável. O sinalizador não cria nem certifica o isolamento. Nunca ligar o socket de produção nem conceder sudo a código de PR sem revisão. Destruir a VM após guardar os resultados, sobretudo se houver cancelamento ou timeout.

O programa usa os comandos revistos do [workflow](../.github/workflows/ci.yml) para Firefox, Docker e SSH. Se o ficheiro mudar, rever o diff e os blocos antes de atualizar o resumo SHA-256 em local_acceptance.py. A compilação de um binário para os testes de processo existentes continua a exigir APOLLO_OFFICE_BUILD_COMMIT igual ao SHA aprovado durante o build e verificação com quality/check_release_identity.py.

## Provas

Cada execução reserva uma pasta nova. Conservar durante pelo menos 30 dias o manifesto, logs, capturas e relatórios JSON, incluindo falhas. A data retain_until indica o mínimo de conservação. A política de armazenamento do PC deve assegurar persistência e expiração. Não há upload automático, assinatura ou eliminação de provas.

O código de saída zero cobre apenas os perfis pedidos. Aceitar um conjunto completo apenas com manifestos do mesmo SHA, todos os perfis exigidos em PASS, hashes verificados e nenhuma prova em falta. NOT_RUN, FAIL ou manifesto ausente não autorizam aprovação. Não substituir os testes de base, Python, Rust, processos, Windows ou os critérios de distribuição por este complemento.
