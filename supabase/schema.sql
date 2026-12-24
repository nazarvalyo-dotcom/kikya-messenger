-- Supabase: SQL Editor -> New query -> Run. Safe to run again; keeps existing data.
create table if not exists public.profiles (
  id uuid primary key references auth.users on delete cascade,
  username text not null unique check (username ~ '^[a-z0-9_]{3,20}$'),
  public_key text check (public_key is null or char_length(public_key) <= 128)
);
-- End-to-end encryption: X25519 public key published by each device (owner may update own row).
alter table public.profiles add column if not exists public_key text;
alter table public.profiles drop constraint if exists profiles_public_key_check;
alter table public.profiles add constraint profiles_public_key_check
  check (public_key is null or char_length(public_key) <= 128);

-- Messages: text, photo, video_note or sticker.
create table if not exists public.messages (
  id bigint generated always as identity primary key,
  sender uuid not null default auth.uid() references public.profiles on delete cascade,
  recipient uuid not null references public.profiles on delete cascade,
  body text not null default '' check (char_length(body) <= 4000),
  kind text not null default 'text',
  media_url text,
  meta jsonb not null default '{}'::jsonb,
  created_at timestamptz not null default now()
);
alter table public.messages add column if not exists kind text not null default 'text';
alter table public.messages add column if not exists media_url text;
alter table public.messages add column if not exists meta jsonb not null default '{}'::jsonb;
alter table public.messages alter column body set default '';
alter table public.messages drop constraint if exists messages_body_check;
alter table public.messages add constraint messages_body_check check (char_length(body) <= 4000);
create index if not exists messages_sender_idx on public.messages (sender, id);
create index if not exists messages_recipient_idx on public.messages (recipient, id);

create table if not exists public.call_signals (
  id bigint generated always as identity primary key,
  call_id uuid not null,
  from_user uuid not null references public.profiles on delete cascade,
  to_user uuid not null references public.profiles on delete cascade,
  kind text not null,
  payload jsonb not null default '{}'::jsonb,
  created_at timestamptz not null default now()
);
create index if not exists call_signals_to_idx on public.call_signals (to_user, id);

-- Sticker packs created by users, their stickers, and each user's installed packs (the store).
create table if not exists public.sticker_packs (
  id bigint generated always as identity primary key,
  owner uuid not null default auth.uid() references public.profiles on delete cascade,
  title text not null check (char_length(title) between 1 and 40),
  description text not null default '' check (char_length(description) <= 160),
  cover_url text,
  published boolean not null default false,
  created_at timestamptz not null default now()
);
create index if not exists sticker_packs_owner_idx on public.sticker_packs (owner, id);
create index if not exists sticker_packs_published_idx on public.sticker_packs (published, id);

create table if not exists public.stickers (
  id bigint generated always as identity primary key,
  pack_id bigint not null references public.sticker_packs on delete cascade,
  image_url text not null,
  emoji text not null default '' check (char_length(emoji) <= 16),
  position int not null default 0,
  created_at timestamptz not null default now()
);
create index if not exists stickers_pack_idx on public.stickers (pack_id, position, id);

create table if not exists public.installed_packs (
  user_id uuid not null default auth.uid() references public.profiles on delete cascade,
  pack_id bigint not null references public.sticker_packs on delete cascade,
  installed_at timestamptz not null default now(),
  primary key (user_id, pack_id)
);

-- Encrypted identity-key backup so a reinstall can restore the same E2EE key by signing in with the password.
-- The blob is encrypted on the device (Argon2id + XSalsa20-Poly1305); the server never sees the key or password-derived key.
create table if not exists public.key_backups (
  user_id uuid primary key references public.profiles on delete cascade,
  backup text not null,
  updated_at timestamptz not null default now()
);

alter table public.profiles enable row level security;
alter table public.messages enable row level security;
alter table public.call_signals enable row level security;
alter table public.sticker_packs enable row level security;
alter table public.stickers enable row level security;
alter table public.installed_packs enable row level security;
alter table public.key_backups enable row level security;

drop policy if exists "signed-in users find profiles" on public.profiles;
create policy "signed-in users find profiles" on public.profiles for select to authenticated using (true);
drop policy if exists "update own encryption key" on public.profiles;
create policy "update own encryption key" on public.profiles for update to authenticated
  using (id = auth.uid()) with check (id = auth.uid());
drop policy if exists "read own conversations" on public.messages;
create policy "read own conversations" on public.messages for select to authenticated
  using (auth.uid() in (sender, recipient));
drop policy if exists "send as yourself" on public.messages;
create policy "send as yourself" on public.messages for insert to authenticated
  with check (sender = auth.uid());
drop policy if exists "read call signals" on public.call_signals;
create policy "read call signals" on public.call_signals for select to authenticated
  using (auth.uid() in (from_user, to_user));
drop policy if exists "send call signals" on public.call_signals;
create policy "send call signals" on public.call_signals for insert to authenticated
  with check (from_user = auth.uid());
drop policy if exists "delete own call signals" on public.call_signals;
create policy "delete own call signals" on public.call_signals for delete to authenticated
  using (from_user = auth.uid());

-- Sticker packs: everyone signed in sees published packs (the store) and their own packs.
drop policy if exists "read sticker packs" on public.sticker_packs;
create policy "read sticker packs" on public.sticker_packs for select to authenticated
  using (published or owner = auth.uid());
drop policy if exists "create own sticker packs" on public.sticker_packs;
create policy "create own sticker packs" on public.sticker_packs for insert to authenticated
  with check (owner = auth.uid());
drop policy if exists "update own sticker packs" on public.sticker_packs;
create policy "update own sticker packs" on public.sticker_packs for update to authenticated
  using (owner = auth.uid()) with check (owner = auth.uid());
drop policy if exists "delete own sticker packs" on public.sticker_packs;
create policy "delete own sticker packs" on public.sticker_packs for delete to authenticated
  using (owner = auth.uid());

drop policy if exists "read stickers" on public.stickers;
create policy "read stickers" on public.stickers for select to authenticated
  using (exists (
    select 1 from public.sticker_packs p
    where p.id = pack_id and (p.published or p.owner = auth.uid())
  ));
drop policy if exists "add own stickers" on public.stickers;
create policy "add own stickers" on public.stickers for insert to authenticated
  with check (exists (
    select 1 from public.sticker_packs p where p.id = pack_id and p.owner = auth.uid()
  ));
drop policy if exists "update own stickers" on public.stickers;
create policy "update own stickers" on public.stickers for update to authenticated
  using (exists (select 1 from public.sticker_packs p where p.id = pack_id and p.owner = auth.uid()))
  with check (exists (select 1 from public.sticker_packs p where p.id = pack_id and p.owner = auth.uid()));
drop policy if exists "delete own stickers" on public.stickers;
create policy "delete own stickers" on public.stickers for delete to authenticated
  using (exists (select 1 from public.sticker_packs p where p.id = pack_id and p.owner = auth.uid()));

drop policy if exists "read own installed packs" on public.installed_packs;
create policy "read own installed packs" on public.installed_packs for select to authenticated
  using (user_id = auth.uid());
drop policy if exists "install packs for self" on public.installed_packs;
create policy "install packs for self" on public.installed_packs for insert to authenticated
  with check (user_id = auth.uid());
drop policy if exists "uninstall own packs" on public.installed_packs;
create policy "uninstall own packs" on public.installed_packs for delete to authenticated
  using (user_id = auth.uid());

-- Key backups: strictly owner-only.
drop policy if exists "read own key backup" on public.key_backups;
create policy "read own key backup" on public.key_backups for select to authenticated
  using (user_id = auth.uid());
drop policy if exists "create own key backup" on public.key_backups;
create policy "create own key backup" on public.key_backups for insert to authenticated
  with check (user_id = auth.uid());
drop policy if exists "update own key backup" on public.key_backups;
create policy "update own key backup" on public.key_backups for update to authenticated
  using (user_id = auth.uid()) with check (user_id = auth.uid());
drop policy if exists "delete own key backup" on public.key_backups;
create policy "delete own key backup" on public.key_backups for delete to authenticated
  using (user_id = auth.uid());

-- Table privileges; row level security above still limits which rows are visible.
grant usage on schema public to authenticated;
grant select, update on public.profiles to authenticated;
grant select, insert on public.messages to authenticated;
grant select, insert, delete on public.call_signals to authenticated;
grant select, insert, update, delete on public.sticker_packs to authenticated;
grant select, insert, update, delete on public.stickers to authenticated;
grant select, insert, delete on public.installed_packs to authenticated;
grant select, insert, update, delete on public.key_backups to authenticated;

create or replace function public.create_profile() returns trigger
language plpgsql security definer set search_path = '' as $$
begin
  insert into public.profiles (id, username) values (new.id, new.raw_user_meta_data ->> 'username');
  return new;
end $$;
drop trigger if exists on_auth_user_created on auth.users;
create trigger on_auth_user_created after insert on auth.users
  for each row execute function public.create_profile();

do $$
begin
  alter publication supabase_realtime add table public.messages;
exception when duplicate_object then null;
end $$;
do $$
begin
  alter publication supabase_realtime add table public.call_signals;
exception when duplicate_object then null;
end $$;

-- Public Storage bucket for chat photos, video notes and sticker images.
-- Anyone with the object URL can view media; uploading requires a signed-in account.
do $$
begin
  insert into storage.buckets (id, name, public)
  values ('kikya-media', 'kikya-media', true)
  on conflict (id) do update set public = true;

  drop policy if exists "kikya media read" on storage.objects;
  create policy "kikya media read" on storage.objects for select to authenticated, anon
    using (bucket_id = 'kikya-media');
  -- Uploads/updates/deletes are limited to the owner's own folder: <kind>/<user-id>/...
  drop policy if exists "kikya media upload" on storage.objects;
  create policy "kikya media upload" on storage.objects for insert to authenticated
    with check (bucket_id = 'kikya-media' and (storage.foldername(name))[2] = auth.uid()::text);
  drop policy if exists "kikya media update" on storage.objects;
  create policy "kikya media update" on storage.objects for update to authenticated
    using (bucket_id = 'kikya-media' and (storage.foldername(name))[2] = auth.uid()::text)
    with check (bucket_id = 'kikya-media' and (storage.foldername(name))[2] = auth.uid()::text);
  drop policy if exists "kikya media delete" on storage.objects;
  create policy "kikya media delete" on storage.objects for delete to authenticated
    using (bucket_id = 'kikya-media' and (storage.foldername(name))[2] = auth.uid()::text);
exception when others then
  raise notice 'Storage setup skipped (create the kikya-media bucket manually if needed): %', sqlerrm;
end $$;
