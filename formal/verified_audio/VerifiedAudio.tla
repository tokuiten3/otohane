--------------------------- MODULE VerifiedAudio ---------------------------
(***************************************************************************)
(* 原音の検証と single-flight のモデル。                                   *)
(*                                                                         *)
(* 約束: with_verified_audio_with_registry /                               *)
(* read_verified_levels_with_registry が成功で返す内容は、その呼び出しが   *)
(* 渡した expected SHA のバイト列から読んだものである。                    *)
(* 害: 記録した SHA と違う音を検証済みとして読み、その測定が元の SHA の鍵  *)
(* で永続キャッシュに残る。                                                *)
(*                                                                         *)
(* ラベルは次のコードの不可分な 1 手に対応する（syscall 1 回、または       *)
(* Mutex を握ったままのメモリ操作 1 区間）。                               *)
(*   v_* g_*  crates/io/src/snapshot.rs  VerifiedAudioRegistry::{verify,get}*)
(*   f_*      旧実装のレジストリ内 SingleFlight の復元（破壊変種）          *)
(*   i_*      snapshot.rs の verify が渡す初期化クロージャと               *)
(*            crates/io/src/audio.rs  StableSource                         *)
(*   w_*      audio.rs  with_verified_audio_with_registry                  *)
(*   Pcm24File::open/scan は i_open～i_hash と同じ固定 fd で照合する。    *)
(*   scan の測定値は SHA と VerifyStable の成功後にのみ使用する。         *)
(*   read は同じ fd と baseline を保持して w_stable1～w_stable2 を反復。 *)
(*   VerifyStable は fd とパスの両方を調べ、登録や再オープンはしない。   *)
(*   p_*      snapshot.rs  read_audio と OpenedAudio::{open,finish}、      *)
(*            VerifiedAudioRegistry::register_known                         *)
(*            （crates/io/src/se/cache.rs の SE 素材とラベルも             *)
(*            StableSource で同じ手順を踏む）                              *)
(*   vs_*     crates/persistence/src/filesystem/source.rs verify_stable_file*)
(*   vc_*     audio.rs  VerifiedFileStamp::verify_current                  *)
(*   env      他プロセスによるファイルの書き換え                           *)
(*   a_*      crates/io/src/envelope_levels.rs  read_verified_levels_*     *)
(*            crates/io/src/observation_cache.rs                          *)
(*            load_or_measure_envelope / store_envelope_nonfatal            *)
(*            single_flight.rs  get_or_try_init                            *)
(*   a_change 測定元の in-place 書き換え                                    *)
(*                                                                         *)
(* a_* は独立した構成。呼び出しごとの検証が同一 SHA のパスを 2 つ確認した   *)
(* 時点から始める。他のキー項目と音声の形状は固定して、測定値は読んだ        *)
(* バイト列で表す。ディスクへの書き込みは成功する公開だけを表す。            *)
(* 測定を実行した側は発行前に照合し、再利用側は返す前に照合する。            *)
(*                                                                         *)
(* 仮定: ファイルの識別（dev・ino・size・mtime・ctime）が等しければバイト  *)
(* 列も等しい。時刻の粗いファイルシステムで同じ刻みの中に同サイズで上書き  *)
(* される場合は範囲外。内容の読取（ハッシュ・PCM）は 1 時点の読取として    *)
(* 扱う（途中で書かれた読取は、直後の verify_stable_file が必ず落とす）。  *)
(* 範囲外: 複数プロセスでのレジストリ共有、ファイルの削除、クラッシュ、    *)
(* SHA-256 と WAV decoder の中身。                                          *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS
    RegistryUsesPathLock,  \* TRUE = パス単位の proof mutex で検証と登録を直列化
    Callers,               \* 同じパスを同時に検証して読むスレッド
    Preparers,             \* 同じパスを準備してレジストリへ登録するスレッド
    MaxWrites,             \* 他プロセスが書き換える回数の上限
    StampFromBaseline,     \* FALSE = 旧手順: stamp を file.metadata() で取り直す
    CallerChecksExpected,  \* FALSE = 旧手順: flight の結果を呼び出しごとに照合しない
    GetVerifiesCurrent,    \* FALSE = 登録済みの項目を現物と照合せずに返す
    EnvelopePaths,         \* 同じ SHA で検証済みの別パス。各パスに 1 呼び出し
    VerifyBeforeShare      \* FALSE = 検証より先に測定結果を SingleFlight に発行

Contents == {"A", "B"}
Inodes == 1..(MaxWrites + 1)
Identities == Inodes \X (0..MaxWrites)
FlightIds == 1..(Cardinality(Callers) + 1)
Threads == Callers \cup Preparers
NoEntry == [sha |-> "none", stamp |-> <<0, 0>>]
EnvelopeSha == "A"

(*--algorithm VerifiedAudio
variables
    pathIno = 1,                \* パスが指す inode
    inode = [i \in Inodes |-> [content |-> "A", ver |-> 0]],
    nextIno = 2,
    hist = [id \in Identities |-> IF id = <<1, 0>> THEN "A" ELSE "none"],
    writes = 0,
    files = NoEntry,            \* AudioPath.proof
    filesLocked = FALSE,
    curFlight = 0,              \* SingleFlight.entries[path]。0 は未登録
    nextFlight = 1,
    ready = [f \in FlightIds |-> NoEntry],
    flightLocked = [f \in FlightIds |-> FALSE],
    expected \in [Callers -> Contents],
    stable = [t \in Threads |-> FALSE],
    verifying = [c \in Callers |-> FALSE],
    witness = [c \in Callers |-> FALSE],
    verifyRet = [c \in Callers |-> "none"],
    ret = [c \in Callers |-> "none"],
    envelopeChanged = {},
    envelopeLocked = FALSE,
    envelopeMemory = "none",
    envelopeDisk = "none",
    envelopeRet = [path \in EnvelopePaths |-> "none"];

define
    Lstat == <<pathIno, inode[pathIno].ver>>
    Fstat(desc) == <<desc, inode[desc].ver>>
    Read(desc) == inode[desc].content
    PathContent == inode[pathIno].content

    \* 成功で返した内容は、その呼び出しの expected のバイト列である。
    ReadsExpectedBytes ==
        \A c \in Callers : ret[c] \in Contents => ret[c] = expected[c]

    \* レジストリと flight が持つ SHA は、stamp が識別するバイト列の SHA である。
    RegistryBindsBytes ==
        /\ files # NoEntry => hist[files.stamp] = files.sha
        /\ \A f \in FlightIds : ready[f] # NoEntry => hist[ready[f].stamp] = ready[f].sha

    \* verify が成功したなら、その呼び出しの間にパスの内容が expected だった時点がある。
    VerifyWitnessed ==
        \A c \in Callers : verifyRet[c] = "ok" => witness[c]

    EnvelopeReadsExpectedBytes ==
        \A path \in EnvelopePaths :
            envelopeRet[path] \in Contents => envelopeRet[path] = EnvelopeSha

    EnvelopeCacheBindsBytes ==
        /\ envelopeMemory \in {"none", EnvelopeSha}
        /\ envelopeDisk \in {"none", EnvelopeSha}
end define;

procedure VerifyStable(vs_fd = 0, vs_base = <<0, 0>>)
begin
    vs_lstat:
        if Lstat # vs_base then
            stable[self] := FALSE;
            return;
        end if;
    vs_fstat:
        stable[self] := (Fstat(vs_fd) = vs_base);
        return;
end procedure;

procedure VerifyCurrent(vc_stamp = <<0, 0>>)
begin
    vc_open:
        call VerifyStable(pathIno, vc_stamp);
        return;
end procedure;

process env = "env"
begin
    e_write:
        while Threads # {} /\ writes < MaxWrites do
            with c \in Contents do
                either
                    \* 同じ inode への上書き
                    hist[<<pathIno, inode[pathIno].ver + 1>>] := c;
                    inode[pathIno] := [content |-> c, ver |-> inode[pathIno].ver + 1];
                or
                    \* rename による置換
                    hist[<<nextIno, 0>>] := c;
                    inode[nextIno] := [content |-> c, ver |-> 0];
                    pathIno := nextIno;
                    nextIno := nextIno + 1;
                end either;
                witness := [x \in Callers |-> witness[x] \/ (verifying[x] /\ c = expected[x])];
            end with;
            writes := writes + 1;
        end while;
end process;

process envelopeMutation \in IF EnvelopePaths = {} THEN {} ELSE {"envelope-mutation"}
begin
    a_change:
        while Cardinality(envelopeChanged) < MaxWrites
              /\ envelopeChanged # EnvelopePaths do
            with path \in EnvelopePaths \ envelopeChanged do
                envelopeChanged := envelopeChanged \cup {path};
            end with;
        end while;
end process;

process envelope \in EnvelopePaths
variables levels = "none", measured = FALSE;
begin
    a_open:
        if self \in envelopeChanged then
            goto a_error;
        end if;
    a_load_disk:
        if envelopeDisk # "none" then
            levels := envelopeDisk;
            goto a_verify_caller;
        end if;
    a_lock:
        await ~envelopeLocked;
        if envelopeMemory # "none" then
            levels := envelopeMemory;
            goto a_verify_caller;
        else
            envelopeLocked := TRUE;
        end if;
    a_measure:
        levels := IF self \in envelopeChanged THEN "B" ELSE EnvelopeSha;
    a_verify_measurement:
        if VerifyBeforeShare /\ self \in envelopeChanged then
            envelopeLocked := FALSE;
            goto a_error;
        end if;
    a_publish:
        envelopeMemory := levels;
        envelopeLocked := FALSE;
        measured := TRUE;
    a_verify_caller:
        if (~measured \/ ~VerifyBeforeShare) /\ self \in envelopeChanged then
            goto a_error;
        end if;
    a_persist:
        if measured then
            envelopeDisk := levels;
        end if;
    a_return:
        envelopeRet[self] := levels;
        goto Done;
    a_error:
        envelopeRet[self] := "err";
end process;

process preparer \in Preparers
variables p_entry = NoEntry, p_fd = 0, p_base = <<0, 0>>, p_sha = "none";
begin
    p_lookup:
        await ~filesLocked;
        if files = NoEntry then
            goto p_open;
        elsif ~GetVerifiesCurrent then
            goto Done;
        else
            filesLocked := TRUE;
            p_entry := files;
        end if;
    p_verify:
        call VerifyCurrent(p_entry.stamp);
    p_checked:
        filesLocked := FALSE;
        if ~stable[self] then
            files := NoEntry;
            curFlight := 0;
        end if;
        goto Done;
    p_open:
        p_fd := pathIno;
    p_baseline:
        p_base := Fstat(p_fd);
    p_stable1:
        call VerifyStable(p_fd, p_base);
    p_hash:
        if ~stable[self] then
            goto Done;
        else
            p_sha := Read(p_fd);
        end if;
    p_stable2:
        call VerifyStable(p_fd, p_base);
    p_finish:
        if ~stable[self] then
            goto Done;
        else
            call VerifyStable(p_fd, p_base);
        end if;
    p_stamp:
        if ~stable[self] then
            goto Done;
        elsif StampFromBaseline then
            call VerifyStable(p_fd, p_base);
        else
            p_base := Fstat(p_fd);
        end if;
    p_invalidate:
        if ~stable[self] then
            goto Done;
        else
            curFlight := 0;
        end if;
    p_insert:
        await ~filesLocked;
        if RegistryUsesPathLock then
            filesLocked := TRUE;
            call VerifyCurrent(p_base);
        else
            files := [sha |-> p_sha, stamp |-> p_base];
            goto Done;
        end if;
    p_registered:
        if stable[self] then
            files := [sha |-> p_sha, stamp |-> p_base];
        end if;
        filesLocked := FALSE;
end process;

process caller \in Callers
variables
    entry = NoEntry, myFlight = 0, fd = 0, base = <<0, 0>>,
    actual = "none", value = "none";
begin
    v_start:
        verifying[self] := TRUE;
        witness[self] := (PathContent = expected[self]);
    g_lookup:
        await ~filesLocked;
        if files = NoEntry then
            if RegistryUsesPathLock then
                filesLocked := TRUE;
                goto i_open;
            else
                goto f_join;
            end if;
        elsif ~GetVerifiesCurrent then
            entry := files;
            goto v_hit;
        else
            filesLocked := TRUE;
            entry := files;
        end if;
    g_verify:
        call VerifyCurrent(entry.stamp);
    g_checked:
        filesLocked := FALSE;
        if ~stable[self] then
            files := NoEntry;
            curFlight := 0;
            goto v_err;
        end if;
    v_hit:
        if entry.sha # expected[self] then
            goto v_err;
        else
            goto v_ok;
        end if;
    f_join:
        if curFlight = 0 then
            curFlight := nextFlight;
            myFlight := nextFlight;
            nextFlight := nextFlight + 1;
        else
            myFlight := curFlight;
        end if;
    f_lock:
        await ~flightLocked[myFlight];
        if ready[myFlight] # NoEntry then
            entry := ready[myFlight];
            goto v_after_flight;
        else
            flightLocked[myFlight] := TRUE;
        end if;
    i_open:
        fd := pathIno;
    i_base:
        base := Fstat(fd);
    i_stable1:
        call VerifyStable(fd, base);
    i_hash:
        if ~stable[self] then
            if RegistryUsesPathLock then
                filesLocked := FALSE;
            else
                flightLocked[myFlight] := FALSE;
            end if;
            goto v_err;
        else
            actual := Read(fd);
        end if;
    i_stable2:
        call VerifyStable(fd, base);
    i_compare:
        if ~stable[self] \/ actual # expected[self] then
            if RegistryUsesPathLock then
                filesLocked := FALSE;
            else
                flightLocked[myFlight] := FALSE;
            end if;
            goto v_err;
        elsif StampFromBaseline then
            call VerifyStable(fd, base);
        end if;
    i_stamp:
        if ~stable[self] then
            if RegistryUsesPathLock then
                filesLocked := FALSE;
            else
                flightLocked[myFlight] := FALSE;
            end if;
            goto v_err;
        else
            entry := [sha |-> actual,
                      stamp |-> IF StampFromBaseline THEN base ELSE Fstat(fd)];
            if RegistryUsesPathLock then
                files := entry;
                filesLocked := FALSE;
                goto v_ok;
            else
                ready[myFlight] := entry;
                flightLocked[myFlight] := FALSE;
            end if;
        end if;
    v_after_flight:
        call VerifyCurrent(entry.stamp);
    v_flight_checked:
        if ~stable[self] then
            curFlight := 0;
            goto v_err;
        elsif CallerChecksExpected /\ entry.sha # expected[self] then
            goto v_err;
        end if;
    v_insert:
        await ~filesLocked;
        files := entry;
    v_ok:
        verifying[self] := FALSE;
        verifyRet[self] := "ok";
    w_open:
        fd := pathIno;
    w_base:
        base := Fstat(fd);
    w_stable1:
        call VerifyStable(fd, base);
    w_match:
        if ~stable[self] \/ Fstat(fd) # entry.stamp then
            goto w_err;
        end if;
    w_read:
        value := Read(fd);
    w_stable2:
        call VerifyStable(fd, base);
    w_current:
        if ~stable[self] then
            goto w_err;
        else
            call VerifyCurrent(entry.stamp);
        end if;
    w_done:
        if stable[self] then
            ret[self] := value;
            goto Done;
        end if;
    w_err:
        ret[self] := "err";
        goto Done;
    v_err:
        verifying[self] := FALSE;
        verifyRet[self] := "err";
        ret[self] := "err";
end process;
end algorithm; *)
=============================================================================
