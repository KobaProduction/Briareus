async ({enabled, extensionIds, updateProfileMode}) => {
                  if (!chrome?.developerPrivate) {
                    throw new Error(
                      'chrome.developerPrivate is unavailable on chrome://extensions'
                    );
                  }

                  if (updateProfileMode) {
                    await chrome.developerPrivate.updateProfileConfiguration({
                      inDeveloperMode: enabled,
                    });
                  }

                  let infos;
                  if (extensionIds === null) {
                    infos = await chrome.developerPrivate.getExtensionsInfo({
                      includeDisabled: true,
                      includeTerminated: true,
                    });
                  } else {
                    infos = [];
                    for (const extensionId of extensionIds) {
                      try {
                        infos.push(await chrome.developerPrivate.getExtensionInfo(extensionId));
                      } catch {
                        // The extension may have disappeared between installation/removal events.
                      }
                    }
                  }

                  const eligible = infos.filter(
                    info => info?.userScriptsAccess?.isEnabled === true
                  );
                  const extensions = [];
                  for (const info of eligible) {
                    const extensionId = info.id;
                    try {
                      await chrome.developerPrivate.updateExtensionConfiguration({
                        extensionId,
                        userScriptsAccess: enabled,
                      });
                      await chrome.developerPrivate.reload(extensionId, {
                        failQuietly: true,
                      });
                      extensions.push({
                        id: extensionId,
                        userScriptsAccess: enabled,
                        ok: true,
                      });
                    } catch (error) {
                      extensions.push({
                        id: extensionId,
                        userScriptsAccess: enabled,
                        ok: false,
                        error: String(error),
                      });
                    }
                  }

                  const profile = updateProfileMode
                    ? await chrome.developerPrivate.getProfileConfiguration()
                    : null;
                  return {
                    inDeveloperMode: profile?.inDeveloperMode ?? null,
                    extensions,
                    eligibleExtensionIds: eligible.map(info => info.id),
                  };
                }
