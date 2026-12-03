package com.acme.app;

import com.acme.store.Repo;
import com.acme.store.*;
import static com.acme.util.Checks.check;
import static com.acme.util.Names.*;
import java.util.List;
import java.util.function.Supplier;

@Service
public class App extends Base implements Runnable {
    private final Repo repo;

    App(Repo repo) {
        this.repo = repo;
    }

    @Override
    public void run() throws StoreError {
        check(repo);
        upper("a");
        helper();
        local();
        super.parent();
        repo.find(1);
        Store store = new Store();
        Store.open();
        List<Item> items = List.of();
        Supplier<Store> make = Store::open;
        String text = """
            not(code);
            """;
    }

    private void local() {}
}
