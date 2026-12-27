//! A disconnected transport must leave the independent kill timer alive
//! even after the job shell exits. The Windows acceptance test waits for it.

pub(crate) const ESCALATION_SECS: u64 = 6;

pub(crate) fn shell(body: std::fmt::Arguments<'_>, t: u64) -> String {
    let boundary = format!("APOLLO_JOB_{}", hex::encode(rand::random::<[u8; 16]>()));
    format!(
        "{{\n_ao_gnu=; _ao_has_gnu_timeout && _ao_gnu=1\n( if [ -n \"$_ao_gnu\" ]; then exec timeout -k 5 {t}s bash -s; else exec bash -s; fi <<'{boundary}'\n{body}\n{boundary}\n) &\n_ao_job=$!\n( while IFS= read -r _ao_line; do :; done; if [ -n \"$_ao_gnu\" ]; then kill -TERM -- \"-$_ao_job\" 2>/dev/null || kill -TERM \"$_ao_job\" 2>/dev/null; ( sleep {ESCALATION_SECS}; kill -KILL -- \"-$_ao_job\" ) >/dev/null 2>&1 & else command -v pkill >/dev/null 2>&1 && pkill -TERM -P \"$_ao_job\" 2>/dev/null; kill -TERM \"$_ao_job\" 2>/dev/null; fi ) <&0 &\n_ao_watch=$!\nwait \"$_ao_job\"; _ao_rc=$?\nkill \"$_ao_watch\" 2>/dev/null\nexit \"$_ao_rc\"\n}}\n"
    )
}
