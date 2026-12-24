-- Supabase: SQL Editor -> New query -> Run. Safe to run again; keeps existing data.
create table if not exists public.profiles (
  id uuid primary key references auth.users on delete cascade,
  username text not null unique check (username ~ '^[a-z0-9_]{3,20}$')
);
create table if not exists public.messages (
  id bigint generated always as identity primary key,
  sender uuid not null default auth.uid() references public.profiles on delete cascade,
  recipient uuid not null references public.profiles on delete cascade,
  body text not null check (char_length(body) between 1 and 4000),
  created_at timestamptz not null default now()
);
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

alter table public.profiles enable row level security;
alter table public.messages enable row level security;
alter table public.call_signals enable row level security;
drop policy if exists "signed-in users find profiles" on public.profiles;
create policy "signed-in users find profiles" on public.profiles for select to authenticated using (true);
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

-- Table privileges; row level security above still limits which rows are visible.
grant usage on schema public to authenticated;
grant select on public.profiles to authenticated;
grant select, insert on public.messages to authenticated;
grant select, insert, delete on public.call_signals to authenticated;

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
