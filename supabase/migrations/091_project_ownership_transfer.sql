begin;

create function public.transfer_project_ownership(p_actor uuid, p_id uuid, p_revision integer, p_target uuid)
returns void language plpgsql security definer set search_path='' as $$
declare
 project public.projects%rowtype;
 administrator public.project_roles%rowtype;
begin
 perform 1 from public.project_access where user_id=p_actor for share;
 if not found then raise exception 'ACCESS_DENIED'; end if;

 select * into project from public.projects where id=p_id for update;
 if not found then raise exception 'PROJECT_NOT_FOUND'; end if;
 if project.owner_id is distinct from p_actor then
  if public.project_permission(p_actor,p_id) is null then raise exception 'PROJECT_NOT_FOUND'; end if;
  raise exception 'ACCESS_DENIED';
 end if;
 if project.revision is distinct from p_revision then raise exception 'REVISION_CONFLICT'; end if;
 if p_target=p_actor then raise exception 'OWNER_REQUIRED'; end if;

 perform 1 from public.project_access a
  join public.project_members m on m.user_id=a.user_id
  where a.user_id=p_target and m.project_id=p_id and m.permission in ('viewer','editor')
  for share of a;
 if not found then raise exception 'PROJECT_TRANSFER_MEMBER_REQUIRED'; end if;

 select * into administrator from public.project_roles where project_id=p_id and id='administrator';
 if not found then raise exception 'PROJECT_ROLE_NOT_FOUND'; end if;

 -- Board writes can lock the board before checking the project. Retry if one is in progress.
 perform 1 from public.kaban_boards where project_id=p_id for no key update nowait;
 update public.kaban_boards set owner_id=p_target where project_id=p_id;

 update public.projects set owner_id=p_target,revision=revision+1,updated_at=now() where id=p_id;
 delete from public.project_members where project_id=p_id and user_id=p_target;
 insert into public.project_members(project_id,user_id,permission,sections,kind,role_id)
  values(p_id,p_actor,administrator.permission,administrator.sections,'executor',administrator.id)
  on conflict(project_id,user_id) do update
   set permission=excluded.permission,sections=excluded.sections,kind=excluded.kind,role_id=excluded.role_id;
 perform public.kaban_signal(id) from public.kaban_boards where project_id=p_id;
exception when lock_not_available then
 raise exception 'PROJECT_BOARD_BUSY';
end $$;

revoke all on function public.transfer_project_ownership(uuid,uuid,integer,uuid) from public,anon,authenticated;
grant execute on function public.transfer_project_ownership(uuid,uuid,integer,uuid) to service_role;
notify pgrst,'reload schema';
commit;
