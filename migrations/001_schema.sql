-- Compatible with the original SQLModel tables. Run explicitly with --init-db.
BEGIN;


CREATE TABLE IF NOT EXISTS audit_logs (
	id SERIAL NOT NULL, 
	user_id INTEGER, 
	user_email VARCHAR NOT NULL, 
	user_name VARCHAR NOT NULL, 
	user_bidang VARCHAR NOT NULL, 
	action VARCHAR NOT NULL, 
	entity VARCHAR NOT NULL, 
	entity_id VARCHAR NOT NULL, 
	description VARCHAR NOT NULL, 
	ip_address VARCHAR NOT NULL, 
	user_agent VARCHAR NOT NULL, 
	details VARCHAR NOT NULL, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id)
)

;

CREATE INDEX IF NOT EXISTS ix_audit_logs_user_id ON audit_logs (user_id);

CREATE INDEX IF NOT EXISTS ix_audit_logs_entity ON audit_logs (entity);

CREATE INDEX IF NOT EXISTS ix_audit_logs_action ON audit_logs (action);

CREATE INDEX IF NOT EXISTS ix_audit_logs_entity_id ON audit_logs (entity_id);

CREATE INDEX IF NOT EXISTS ix_audit_logs_user_email ON audit_logs (user_email);

CREATE INDEX IF NOT EXISTS ix_audit_logs_created_at ON audit_logs (created_at);


CREATE TABLE IF NOT EXISTS kategori_belanja (
	id SERIAL NOT NULL, 
	nomor INTEGER, 
	jenis VARCHAR, 
	kategori VARCHAR, 
	ket VARCHAR, 
	PRIMARY KEY (id)
)

;


CREATE TABLE IF NOT EXISTS master_bidangs (
	id SERIAL NOT NULL, 
	kode VARCHAR NOT NULL, 
	nama VARCHAR NOT NULL, 
	deskripsi VARCHAR NOT NULL, 
	PRIMARY KEY (id)
)

;

CREATE UNIQUE INDEX IF NOT EXISTS ix_master_bidangs_kode ON master_bidangs (kode);


CREATE TABLE IF NOT EXISTS master_jenis_kejadians (
	id SERIAL NOT NULL, 
	nama VARCHAR NOT NULL, 
	kategori VARCHAR NOT NULL, 
	warna_badge VARCHAR NOT NULL, 
	urutan INTEGER NOT NULL, 
	PRIMARY KEY (id)
)

;

CREATE UNIQUE INDEX IF NOT EXISTS ix_master_jenis_kejadians_nama ON master_jenis_kejadians (nama);


CREATE TABLE IF NOT EXISTS ta_opd (
	id_sub_pd SERIAL NOT NULL, 
	id_pd INTEGER, 
	kode VARCHAR NOT NULL, 
	nama_pd VARCHAR NOT NULL, 
	nip_kepala VARCHAR NOT NULL, 
	nama_kepala VARCHAR NOT NULL, 
	is_pd INTEGER NOT NULL, 
	bidangurusan VARCHAR NOT NULL, 
	nama_pd_singkat VARCHAR NOT NULL, 
	jabatan_kepala VARCHAR NOT NULL, 
	alamat VARCHAR NOT NULL, 
	telp VARCHAR NOT NULL, 
	email VARCHAR NOT NULL, 
	aktif INTEGER NOT NULL, 
	PRIMARY KEY (id_sub_pd)
)

;


CREATE TABLE IF NOT EXISTS rincian_anggaran (
	id SERIAL NOT NULL, 
	id_pd INTEGER, 
	id_kategori INTEGER, 
	uraian VARCHAR, 
	uraian_belanja VARCHAR, 
	anggaran NUMERIC, 
	tags VARCHAR, 
	PRIMARY KEY (id), 
	FOREIGN KEY(id_pd) REFERENCES ta_opd (id_sub_pd), 
	FOREIGN KEY(id_kategori) REFERENCES kategori_belanja (id)
)

;

CREATE INDEX IF NOT EXISTS ix_rincian_anggaran_id_kategori ON rincian_anggaran (id_kategori);

CREATE INDEX IF NOT EXISTS ix_rincian_anggaran_id_pd ON rincian_anggaran (id_pd);


CREATE TABLE IF NOT EXISTS users (
	id SERIAL NOT NULL, 
	email VARCHAR NOT NULL, 
	name VARCHAR NOT NULL, 
	avatar VARCHAR NOT NULL, 
	role VARCHAR NOT NULL, 
	bidang VARCHAR NOT NULL, 
	no_hp VARCHAR NOT NULL, 
	opd_id INTEGER, 
	is_active BOOLEAN NOT NULL, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	updated_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(opd_id) REFERENCES ta_opd (id_sub_pd)
)

;

CREATE UNIQUE INDEX IF NOT EXISTS ix_users_email ON users (email);

CREATE INDEX IF NOT EXISTS ix_users_opd_id ON users (opd_id);


CREATE TABLE IF NOT EXISTS dokumen_perencanaans (
	id SERIAL NOT NULL, 
	nama VARCHAR NOT NULL, 
	alias VARCHAR NOT NULL, 
	jenis VARCHAR NOT NULL, 
	tahun_awal INTEGER NOT NULL, 
	tahun_akhir INTEGER NOT NULL, 
	tahun_rencana INTEGER NOT NULL, 
	opd_id INTEGER, 
	status VARCHAR NOT NULL, 
	is_active BOOLEAN NOT NULL, 
	is_default BOOLEAN NOT NULL, 
	deskripsi VARCHAR NOT NULL, 
	created_by_id INTEGER, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	updated_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(opd_id) REFERENCES ta_opd (id_sub_pd), 
	FOREIGN KEY(created_by_id) REFERENCES users (id)
)

;

CREATE INDEX IF NOT EXISTS ix_dokumen_perencanaans_opd_id ON dokumen_perencanaans (opd_id);

CREATE INDEX IF NOT EXISTS ix_dokumen_perencanaans_alias ON dokumen_perencanaans (alias);


CREATE TABLE IF NOT EXISTS surat (
	id SERIAL NOT NULL, 
	jenis_surat VARCHAR NOT NULL, 
	nomor_surat VARCHAR NOT NULL, 
	tanggal_surat DATE NOT NULL, 
	pihak VARCHAR NOT NULL, 
	perihal VARCHAR NOT NULL, 
	keterangan VARCHAR NOT NULL, 
	created_by_id INTEGER, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	updated_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(created_by_id) REFERENCES users (id)
)

;

CREATE INDEX IF NOT EXISTS ix_surat_tanggal_surat ON surat (tanggal_surat);

CREATE INDEX IF NOT EXISTS ix_surat_jenis_surat ON surat (jenis_surat);


CREATE TABLE IF NOT EXISTS agenda (
	id SERIAL NOT NULL, 
	judul VARCHAR NOT NULL, 
	kategori VARCHAR NOT NULL, 
	tanggal DATE NOT NULL, 
	jam_mulai VARCHAR NOT NULL, 
	jam_selesai VARCHAR NOT NULL, 
	tempat VARCHAR NOT NULL, 
	bidang VARCHAR NOT NULL, 
	keterangan VARCHAR NOT NULL, 
	surat_id INTEGER, 
	drive_folder_id VARCHAR NOT NULL, 
	calendar_event_id VARCHAR NOT NULL, 
	calendar_synced_at TIMESTAMP WITHOUT TIME ZONE, 
	created_by_id INTEGER, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	updated_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(surat_id) REFERENCES surat (id), 
	FOREIGN KEY(created_by_id) REFERENCES users (id)
)

;

CREATE INDEX IF NOT EXISTS ix_agenda_bidang ON agenda (bidang);

CREATE INDEX IF NOT EXISTS ix_agenda_tanggal ON agenda (tanggal);

CREATE INDEX IF NOT EXISTS ix_agenda_surat_id ON agenda (surat_id);


CREATE TABLE IF NOT EXISTS attachment_surat (
	id SERIAL NOT NULL, 
	surat_id INTEGER NOT NULL, 
	drive_file_id VARCHAR NOT NULL, 
	drive_link VARCHAR NOT NULL, 
	filename VARCHAR NOT NULL, 
	mime_type VARCHAR NOT NULL, 
	size_bytes INTEGER NOT NULL, 
	uploaded_by_id INTEGER, 
	uploaded_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(surat_id) REFERENCES surat (id), 
	FOREIGN KEY(uploaded_by_id) REFERENCES users (id)
)

;

CREATE INDEX IF NOT EXISTS ix_attachment_surat_surat_id ON attachment_surat (surat_id);


CREATE TABLE IF NOT EXISTS kejadians (
	id SERIAL NOT NULL, 
	dokumen_id INTEGER NOT NULL, 
	tanggal_kejadian TIMESTAMP WITHOUT TIME ZONE, 
	waktu_mulai VARCHAR NOT NULL, 
	waktu_selesai VARCHAR NOT NULL, 
	lokasi VARCHAR NOT NULL, 
	jenis_kejadian VARCHAR NOT NULL, 
	judul_kejadian VARCHAR NOT NULL, 
	uraian_kronologi TEXT NOT NULL, 
	pihak_pengusul TEXT NOT NULL, 
	hasil_pembahasan TEXT NOT NULL, 
	dasar_dokumen_keputusan TEXT NOT NULL, 
	bidang_pj VARCHAR NOT NULL, 
	perubahan_indikator_target TEXT NOT NULL, 
	perubahan_pagu TEXT NOT NULL, 
	program_kegiatan_terkait TEXT NOT NULL, 
	created_by_id INTEGER, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	updated_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(dokumen_id) REFERENCES dokumen_perencanaans (id), 
	FOREIGN KEY(created_by_id) REFERENCES users (id)
)

;

CREATE INDEX IF NOT EXISTS ix_kejadians_dokumen_id ON kejadians (dokumen_id);

CREATE INDEX IF NOT EXISTS ix_kejadians_jenis_kejadian ON kejadians (jenis_kejadian);

CREATE INDEX IF NOT EXISTS ix_kejadians_bidang_pj ON kejadians (bidang_pj);

CREATE INDEX IF NOT EXISTS ix_kejadians_tanggal_kejadian ON kejadians (tanggal_kejadian);


CREATE TABLE IF NOT EXISTS foto (
	id SERIAL NOT NULL, 
	agenda_id INTEGER NOT NULL, 
	drive_file_id VARCHAR NOT NULL, 
	drive_link VARCHAR NOT NULL, 
	filename VARCHAR NOT NULL, 
	mime_type VARCHAR NOT NULL, 
	size_bytes INTEGER NOT NULL, 
	uploaded_by_id INTEGER, 
	uploaded_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(agenda_id) REFERENCES agenda (id), 
	FOREIGN KEY(uploaded_by_id) REFERENCES users (id)
)

;

CREATE INDEX IF NOT EXISTS ix_foto_agenda_id ON foto (agenda_id);


CREATE TABLE IF NOT EXISTS lampiran_kejadians (
	id SERIAL NOT NULL, 
	kejadian_id INTEGER NOT NULL, 
	tipe_lampiran VARCHAR NOT NULL, 
	judul VARCHAR NOT NULL, 
	file_name VARCHAR NOT NULL, 
	mime_type VARCHAR NOT NULL, 
	file_size INTEGER NOT NULL, 
	g_drive_file_id VARCHAR NOT NULL, 
	g_drive_web_view_link VARCHAR NOT NULL, 
	g_drive_download_link VARCHAR NOT NULL, 
	external_url VARCHAR NOT NULL, 
	created_at TIMESTAMP WITHOUT TIME ZONE, 
	PRIMARY KEY (id), 
	FOREIGN KEY(kejadian_id) REFERENCES kejadians (id)
)

;

CREATE INDEX IF NOT EXISTS ix_lampiran_kejadians_kejadian_id ON lampiran_kejadians (kejadian_id);

COMMIT;